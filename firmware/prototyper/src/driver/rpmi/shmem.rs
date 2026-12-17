//! Device-tree binding and concurrent shared-memory queue transport for RPMI.

use alloc::{boxed::Box, sync::Arc, vec};
use core::hint::spin_loop;
use rpmi::{
    message::{self, Header, MessageType, NOTIFICATION_SERVICE_ID},
    shmem,
};
use runtime::{
    Error, Result,
    boot::DeviceTreeView,
    memory::{MmioRegion, PhysAddrRange, RegRange, Shmem, io_barrier},
    sync::SpinLock,
    timer,
};

use super::MessageChannel;
use crate::{
    devicetree::{find_unique, is_compatible, phandle, u32_property},
    harts,
};

const COMPATIBLE: &str = "riscv,rpmi-shmem-mbox";
const REQUEST_TIMEOUT_US: u64 = 20_000;
const HEADER_WORDS: usize = message::HEADER_SIZE_BYTES / shmem::WORD_SIZE_BYTES;

const TOKEN_COUNT: usize = u16::MAX as usize + 1;
const TOKEN_STATE_BYTES: usize = TOKEN_COUNT / 4;
const TOKENS_PER_BLOCK: usize = 64;
const TOKEN_BLOCK_COUNT: usize = TOKEN_COUNT / TOKENS_PER_BLOCK;
const TOKEN_SUMMARY_WORDS: usize = TOKEN_BLOCK_COUNT / u64::BITS as usize;

pub(super) struct DiscoveredChannel {
    pub(super) controller: u32,
    pub(super) channel: Arc<dyn MessageChannel>,
    pub(super) pmp_ranges: [Option<PhysAddrRange>; 5],
}

/// Discovers the FDT shared-memory RPMI mailbox and acquires its queues and doorbell.
pub(super) fn discover(fdt: &DeviceTreeView<'_>) -> Result<Option<DiscoveredChannel>> {
    let Some(node) = find_unique(fdt, |node, _| {
        Ok(is_compatible(node, &[COMPATIBLE]).then_some(node))
    })?
    else {
        return Ok(None);
    };

    let controller = phandle(node).ok_or(Error::InvalidParam)?;
    if u32_property(node, "#mbox-cells") != Some(1) {
        return Err(Error::InvalidParam);
    }

    let slot_size =
        usize::try_from(u32_property(node, "riscv,slot-size").ok_or(Error::InvalidParam)?)
            .map_err(|_| Error::InvalidParam)?;
    if slot_size < shmem::MIN_SLOT_SIZE_BYTES || !slot_size.is_power_of_two() {
        return Err(Error::InvalidParam);
    }

    let a2p_req = fdt
        .reg_by_name(node, "a2p-req")?
        .ok_or(Error::InvalidParam)?;
    let p2a_ack = fdt
        .reg_by_name(node, "p2a-ack")?
        .ok_or(Error::InvalidParam)?;
    let p2a_req = fdt.reg_by_name(node, "p2a-req")?;
    let a2p_ack = fdt.reg_by_name(node, "a2p-ack")?;
    if p2a_req.is_some() != a2p_ack.is_some() {
        return Err(Error::InvalidParam);
    }

    let request_slots = queue_message_slots(a2p_req.as_range(), slot_size)?;
    let ack_slots = queue_message_slots(p2a_ack.as_range(), slot_size)?;
    let timeout_ticks = timeout_ticks(harts::timebase_frequency_hz().ok_or(Error::InvalidState)?)?;

    let doorbell_spec = if let Some(reg) = fdt.reg_by_name(node, "a2p-doorbell")? {
        if !reg.start().is_aligned_to(shmem::WORD_SIZE_BYTES) || reg.size() < shmem::WORD_SIZE_BYTES
        {
            return Err(Error::InvalidParam);
        }
        let value = u32_property(node, "riscv,a2p-doorbell-value").unwrap_or(1);
        Some((reg, value))
    } else {
        None
    };

    // Trusts the platform to reset the shared queues and invalidate stale
    // transactions across firmware restarts.
    let doorbell = match doorbell_spec {
        Some((reg, value)) => Some((MmioRegion::acquire(reg)?, value)),
        None => None,
    };
    let request = Shmem::acquire(a2p_req.as_range())?;
    let ack = Shmem::acquire(p2a_ack.as_range())?;
    if let Some(reg) = p2a_req {
        let _ = Shmem::acquire(reg.as_range())?;
    }
    if let Some(reg) = a2p_ack {
        let _ = Shmem::acquire(reg.as_range())?;
    }

    let pmp_ranges = [
        doorbell.as_ref().map(|(registers, _)| registers.range()),
        Some(request.range()),
        Some(ack.range()),
        p2a_req.map(RegRange::as_range),
        a2p_ack.map(RegRange::as_range),
    ];

    let response_words =
        (slot_size - message::HEADER_SIZE_BYTES).min(u16::MAX as usize) / shmem::WORD_SIZE_BYTES;
    Ok(Some(DiscoveredChannel {
        controller,
        channel: Arc::new(ShmemMailbox {
            request,
            ack,
            doorbell,
            slot_size,
            request_slots,
            ack_slots,
            response_words,
            timeout_ticks,
            request_lock: SpinLock::new(()),
            ack_lock: SpinLock::new(()),
            tokens: SpinLock::new(TokenTable::new()),
        }),
        pmp_ranges,
    }))
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum TokenState {
    Free,
    InFlight,
    Quarantined,
    Unknown,
}

/// Fixed 16-bit token state table with a 64-bit summary bitmap for bounded scans.
struct TokenTable {
    states: Box<[u8]>,
    free_counts: Box<[u8]>,
    free_blocks: [u64; TOKEN_SUMMARY_WORDS],
    next_block: usize,
    next_offset: usize,
}

impl TokenTable {
    fn new() -> Self {
        Self {
            states: vec![0; TOKEN_STATE_BYTES].into_boxed_slice(),
            free_counts: vec![TOKENS_PER_BLOCK as u8; TOKEN_BLOCK_COUNT].into_boxed_slice(),
            free_blocks: [u64::MAX; TOKEN_SUMMARY_WORDS],
            next_block: 0,
            next_offset: 0,
        }
    }

    fn reserve(&mut self) -> Option<u16> {
        while let Some(block) = self.find_free_block() {
            for offset in 0..TOKENS_PER_BLOCK {
                let slot = (self.next_offset + offset) % TOKENS_PER_BLOCK;
                let token = block * TOKENS_PER_BLOCK + slot;
                if self.state(token as u16) != TokenState::Free {
                    continue;
                }
                self.set_state(token as u16, TokenState::InFlight);
                self.free_counts[block] -= 1;
                if self.free_counts[block] == 0 {
                    self.clear_free_block(block);
                }
                self.next_offset = (slot + 1) % TOKENS_PER_BLOCK;
                if self.next_offset == 0 {
                    self.next_block = (block + 1) % TOKEN_BLOCK_COUNT;
                } else {
                    self.next_block = block;
                }
                return Some(token as u16);
            }
            self.clear_free_block(block);
        }
        None
    }

    fn quarantine(&mut self, token: u16) {
        if self.state(token) == TokenState::InFlight {
            self.set_state(token, TokenState::Quarantined);
        }
    }

    fn release(&mut self, token: u16, expected: TokenState) {
        if self.state(token) != expected {
            return;
        }
        self.set_state(token, TokenState::Free);
        let block = usize::from(token) / TOKENS_PER_BLOCK;
        let was_full = self.free_counts[block] == 0;
        self.free_counts[block] += 1;
        if was_full {
            self.set_free_block(block);
        }
    }

    fn find_free_block(&self) -> Option<usize> {
        let first_word = self.next_block / u64::BITS as usize;
        let first_bit = self.next_block % u64::BITS as usize;
        for offset in 0..TOKEN_SUMMARY_WORDS {
            let word = (first_word + offset) % TOKEN_SUMMARY_WORDS;
            let mut available = self.free_blocks[word];
            if offset == 0 {
                available &= u64::MAX << first_bit;
            }
            if available != 0 {
                return Some(word * u64::BITS as usize + available.trailing_zeros() as usize);
            }
        }
        if first_bit != 0 {
            let available = self.free_blocks[first_word] & ((1u64 << first_bit) - 1);
            if available != 0 {
                return Some(first_word * u64::BITS as usize + available.trailing_zeros() as usize);
            }
        }
        None
    }

    fn clear_free_block(&mut self, block: usize) {
        let word = block / u64::BITS as usize;
        let bit = block % u64::BITS as usize;
        self.free_blocks[word] &= !(1u64 << bit);
    }

    fn set_free_block(&mut self, block: usize) {
        let word = block / u64::BITS as usize;
        let bit = block % u64::BITS as usize;
        self.free_blocks[word] |= 1u64 << bit;
    }

    fn state(&self, token: u16) -> TokenState {
        let index = usize::from(token);
        let shift = (index % 4) * 2;
        match (self.states[index / 4] >> shift) & 0b11 {
            0 => TokenState::Free,
            1 => TokenState::InFlight,
            2 => TokenState::Quarantined,
            _ => TokenState::Unknown,
        }
    }

    fn set_state(&mut self, token: u16, state: TokenState) {
        let index = usize::from(token);
        let shift = (index % 4) * 2;
        let mask = 0b11 << shift;
        self.states[index / 4] = (self.states[index / 4] & !mask) | ((state as u8) << shift);
    }
}

struct Deadline {
    start: u64,
    ticks: u64,
}

impl Deadline {
    fn start(ticks: u64) -> Result<Self> {
        Ok(Self {
            start: timer::now()?.ok_or(Error::Io)?,
            ticks,
        })
    }

    fn check(&self) -> Result<()> {
        if timer::now()?.ok_or(Error::Io)?.wrapping_sub(self.start) >= self.ticks {
            return Err(Error::Timeout);
        }
        Ok(())
    }
}

/// Concurrent A2P/P2A shared-memory RPMI mailbox.
struct ShmemMailbox {
    request: Shmem,
    ack: Shmem,
    doorbell: Option<(MmioRegion, u32)>,
    slot_size: usize,
    request_slots: u32,
    ack_slots: u32,
    response_words: usize,
    timeout_ticks: u64,
    request_lock: SpinLock<()>,
    ack_lock: SpinLock<()>,
    tokens: SpinLock<TokenTable>,
}

impl MessageChannel for ShmemMailbox {
    fn response_words(&self) -> usize {
        self.response_words
    }

    fn notify(&self) -> Result<()> {
        self.ring_doorbell()
    }

    fn exchange(
        &self,
        group: u16,
        service: u8,
        request: &[u32],
        response: &mut [u32],
    ) -> Result<usize> {
        let data_len = request
            .len()
            .checked_mul(shmem::WORD_SIZE_BYTES)
            .and_then(|bytes| u16::try_from(bytes).ok())
            .filter(|&bytes| usize::from(bytes) + message::HEADER_SIZE_BYTES <= self.slot_size)
            .ok_or(Error::InvalidParam)?;
        if service == NOTIFICATION_SERVICE_ID {
            return Err(Error::InvalidParam);
        }

        let send_deadline = Deadline::start(self.timeout_ticks)?;
        let token = self.reserve_token(&send_deadline)?;
        let header = Header {
            service_group_id: group,
            service_id: service,
            flags: MessageType::NormalRequest as u8,
            data_len,
            token,
        };

        let mut published = false;
        let mut consumed = false;
        let result = self.run_exchange(
            header,
            request,
            response,
            &send_deadline,
            &mut published,
            &mut consumed,
        );

        if published && !consumed {
            self.tokens.lock().quarantine(token);
        } else {
            self.tokens.lock().release(token, TokenState::InFlight);
        }
        result
    }
}

impl ShmemMailbox {
    fn run_exchange(
        &self,
        header: Header,
        request: &[u32],
        response: &mut [u32],
        send_deadline: &Deadline,
        published: &mut bool,
        consumed: &mut bool,
    ) -> Result<usize> {
        self.publish(header, request, send_deadline, published)?;
        let recv_deadline = Deadline::start(self.timeout_ticks)?;
        loop {
            recv_deadline.check()?;
            if let Some(words) = self.try_receive(header, response, &recv_deadline, consumed)? {
                return Ok(words);
            }
            spin_loop();
        }
    }

    fn reserve_token(&self, deadline: &Deadline) -> Result<u16> {
        loop {
            deadline.check()?;
            let Some(mut tokens) = self.tokens.try_lock() else {
                spin_loop();
                continue;
            };
            return tokens.reserve().ok_or(Error::Failed);
        }
    }

    fn publish(
        &self,
        header: Header,
        request: &[u32],
        deadline: &Deadline,
        published: &mut bool,
    ) -> Result<()> {
        loop {
            deadline.check()?;
            let Some(_request_guard) = self.request_lock.try_lock() else {
                spin_loop();
                continue;
            };
            let (head, tail) = self.queue_indices(self.request, self.request_slots)?;
            let next_tail = advance(tail, self.request_slots);
            if next_tail == head {
                drop(_request_guard);
                spin_loop();
                continue;
            }

            let offset = self.message_offset(tail);
            for (index, word) in encode_header(header)
                .into_iter()
                .chain(request.iter().copied())
                .enumerate()
            {
                write_word(self.request, offset + shmem::WORD_SIZE_BYTES * index, word)?;
            }
            deadline.check()?;
            io_barrier();

            // Treat an unsuccessful tail write as published because it may have reached memory.
            *published = true;
            write_word(
                self.request,
                shmem::TAIL_SLOT_INDEX * self.slot_size + shmem::QUEUE_INDEX_OFFSET_BYTES,
                next_tail,
            )?;
            self.ring_doorbell()?;
            return Ok(());
        }
    }

    fn try_receive(
        &self,
        request: Header,
        response: &mut [u32],
        deadline: &Deadline,
        consumed: &mut bool,
    ) -> Result<Option<usize>> {
        deadline.check()?;

        let (head, tail, first) = {
            let Some(_ack_guard) = self.ack_lock.try_lock() else {
                return Ok(None);
            };
            let (head, tail) = self.queue_indices(self.ack, self.ack_slots)?;
            if head == tail {
                return Ok(None);
            }

            let first = self.read_header(head)?;
            if first.token != request.token {
                let Some(mut tokens) = self.tokens.try_lock() else {
                    return Ok(None);
                };
                match tokens.state(first.token) {
                    TokenState::Quarantined => {
                        self.consume_head(head)?;
                        tokens.release(first.token, TokenState::Quarantined);
                        return Ok(None);
                    }
                    TokenState::Free => {
                        self.consume_head(head)?;
                        return Ok(None);
                    }
                    TokenState::Unknown => {
                        self.consume_head(head)?;
                        return Err(Error::Io);
                    }
                    TokenState::InFlight => {}
                }
            }
            (head, tail, first)
        };

        let queued = distance(head, tail, self.ack_slots);
        let candidate = if first.token == request.token {
            Some(head)
        } else {
            // Scan without holding the consumer lock, then revalidate before mutating the queue.
            let mut candidate = None;
            for offset in 1..queued {
                if offset % 16 == 0 {
                    deadline.check()?;
                }
                let index = advance_by(head, offset, self.ack_slots);
                if self.read_header(index)?.token == request.token {
                    candidate = Some(index);
                    break;
                }
            }
            candidate
        };
        let Some(candidate) = candidate else {
            return Ok(None);
        };

        deadline.check()?;
        let Some(_ack_guard) = self.ack_lock.try_lock() else {
            return Ok(None);
        };
        let (head, tail) = self.queue_indices(self.ack, self.ack_slots)?;
        let queued = distance(head, tail, self.ack_slots);
        if distance(head, candidate, self.ack_slots) >= queued {
            return Ok(None);
        }

        let ack = self.read_header(candidate)?;
        if ack.token != request.token {
            return Ok(None);
        }
        deadline.check()?;

        let head_header = if candidate == head {
            ack
        } else {
            self.read_header(head)?
        };
        let result = self.validate_ack(request, ack, response.len());
        if let Ok(words) = result {
            self.read_ack_payload(candidate, words, response)?;
        }
        if candidate != head {
            // Preserve the unmatched head message in the selected slot before advancing.
            self.move_head_to(head, candidate, head_header)?;
        }
        self.consume_head(head)?;
        *consumed = true;
        result.map(Some)
    }

    fn validate_ack(&self, request: Header, ack: Header, response_len: usize) -> Result<usize> {
        let bytes = usize::from(ack.data_len);
        if ack.flags != MessageType::Acknowledgement as u8
            || ack.service_group_id != request.service_group_id
            || ack.service_id != request.service_id
            || bytes < shmem::WORD_SIZE_BYTES
            || !bytes.is_multiple_of(shmem::WORD_SIZE_BYTES)
            || bytes + message::HEADER_SIZE_BYTES > self.slot_size
            || bytes / shmem::WORD_SIZE_BYTES > response_len
        {
            return Err(Error::Io);
        }
        Ok(bytes / shmem::WORD_SIZE_BYTES)
    }

    fn read_ack_payload(&self, index: u32, words: usize, response: &mut [u32]) -> Result<()> {
        let offset = self.message_offset(index);
        for (word_index, word) in response[..words].iter_mut().enumerate() {
            *word = read_word(
                self.ack,
                offset + shmem::WORD_SIZE_BYTES * (word_index + HEADER_WORDS),
            )?;
        }
        Ok(())
    }

    fn move_head_to(&self, source: u32, destination: u32, header: Header) -> Result<()> {
        let bytes = usize::from(header.data_len);
        let words = if bytes.is_multiple_of(shmem::WORD_SIZE_BYTES)
            && bytes + message::HEADER_SIZE_BYTES <= self.slot_size
        {
            HEADER_WORDS + bytes / shmem::WORD_SIZE_BYTES
        } else {
            HEADER_WORDS
        };
        let source_offset = self.message_offset(source);
        let destination_offset = self.message_offset(destination);
        for index in 0..words {
            let value = read_word(self.ack, source_offset + shmem::WORD_SIZE_BYTES * index)?;
            write_word(
                self.ack,
                destination_offset + shmem::WORD_SIZE_BYTES * index,
                value,
            )?;
        }
        Ok(())
    }

    fn read_header(&self, index: u32) -> Result<Header> {
        let offset = self.message_offset(index);
        let first = read_word(self.ack, offset)?;
        let second = read_word(self.ack, offset + shmem::WORD_SIZE_BYTES)?;
        Ok(decode_header([first, second]))
    }

    fn consume_head(&self, head: u32) -> Result<()> {
        io_barrier();
        write_word(
            self.ack,
            shmem::HEAD_SLOT_INDEX * self.slot_size + shmem::QUEUE_INDEX_OFFSET_BYTES,
            advance(head, self.ack_slots),
        )?;
        io_barrier();
        Ok(())
    }

    fn queue_indices(&self, queue: Shmem, count: u32) -> Result<(u32, u32)> {
        let head = read_word(
            queue,
            shmem::HEAD_SLOT_INDEX * self.slot_size + shmem::QUEUE_INDEX_OFFSET_BYTES,
        )?;
        let tail = read_word(
            queue,
            shmem::TAIL_SLOT_INDEX * self.slot_size + shmem::QUEUE_INDEX_OFFSET_BYTES,
        )?;
        io_barrier();
        if head >= count || tail >= count {
            return Err(Error::Io);
        }
        Ok((head, tail))
    }

    fn ring_doorbell(&self) -> Result<()> {
        io_barrier();
        if let Some((registers, value)) = &self.doorbell {
            registers.write(0, value.to_le())
        } else {
            Ok(())
        }
    }

    fn message_offset(&self, index: u32) -> usize {
        (shmem::MESSAGE_SLOT_START_INDEX + index as usize) * self.slot_size
    }
}

fn queue_message_slots(range: runtime::memory::PhysAddrRange, slot_size: usize) -> Result<u32> {
    if !range.start().is_aligned_to(slot_size) || !range.size().is_multiple_of(slot_size) {
        return Err(Error::InvalidParam);
    }
    let messages = (range.size() / slot_size)
        .checked_sub(shmem::MESSAGE_SLOT_START_INDEX)
        .ok_or(Error::InvalidParam)?;
    u32::try_from(messages)
        .ok()
        .filter(|&count| count >= 2)
        .ok_or(Error::InvalidParam)
}

fn timeout_ticks(frequency_hz: u32) -> Result<u64> {
    if frequency_hz == 0 {
        return Err(Error::InvalidParam);
    }
    let ticks = u64::from(frequency_hz)
        .checked_mul(REQUEST_TIMEOUT_US)
        .ok_or(Error::InvalidParam)?
        .div_ceil(1_000_000);
    Ok(ticks.max(1))
}

fn read_word(queue: Shmem, offset: usize) -> Result<u32> {
    queue.read_u32(offset).map(u32::from_le)
}

fn write_word(queue: Shmem, offset: usize, value: u32) -> Result<()> {
    queue.write_u32(offset, value.to_le())
}

fn encode_header(header: Header) -> [u32; 2] {
    [
        u32::from(header.service_group_id)
            | (u32::from(header.service_id) << message::HEADER_WORD0_SERVICE_ID_SHIFT)
            | (u32::from(header.flags) << message::HEADER_WORD0_FLAGS_SHIFT),
        u32::from(header.data_len) | (u32::from(header.token) << message::HEADER_WORD1_TOKEN_SHIFT),
    ]
}

fn decode_header(words: [u32; 2]) -> Header {
    Header {
        service_group_id: words[0] as u16,
        service_id: (words[0] >> message::HEADER_WORD0_SERVICE_ID_SHIFT) as u8,
        flags: (words[0] >> message::HEADER_WORD0_FLAGS_SHIFT) as u8,
        data_len: words[1] as u16,
        token: (words[1] >> message::HEADER_WORD1_TOKEN_SHIFT) as u16,
    }
}

fn advance(index: u32, count: u32) -> u32 {
    let next = index + 1;
    if next == count { 0 } else { next }
}

fn advance_by(index: u32, offset: u32, count: u32) -> u32 {
    let until_wrap = count - index;
    if offset >= until_wrap {
        offset - until_wrap
    } else {
        index + offset
    }
}

fn distance(head: u32, tail: u32, count: u32) -> u32 {
    if tail >= head {
        tail - head
    } else {
        count - head + tail
    }
}
