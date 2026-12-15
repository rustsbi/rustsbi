//! RPMI CPPC service-group client and fast-channel backend.

use alloc::{boxed::Box, sync::Arc, vec};
use rpmi::{
    cppc::{
        self,
        fast_channel::{self, FastChannelMode},
    },
    service_group,
};
use runtime::{
    Error, Result,
    boot::DeviceTreeView,
    hart::HartId,
    memory::{MmioRegion, PhysAddr, PhysAddrRange, Shmem, io_barrier},
};
use sbi_spec::cppc::register;

use super::CppcBackend;
use crate::driver::rpmi::{RpmiBus, version_major};

const CPPC_COMPATIBLE: &str = "riscv,rpmi-cppc";
const PMP_GRANULARITY: usize = 4;

pub(super) struct RpmiCppc {
    bus: Arc<RpmiBus>,
    harts: Box<[Option<ManagedHart>]>,
    fast: Option<FastChannel>,
}

struct ManagedHart {
    id: u32,
    request_offset: usize,
    fast_widths: [Option<u32>; 2],
}

struct FastChannel {
    window: Shmem,
    notify: FastChannelNotify,
    mode: FastChannelMode,
}

enum FastChannelNotify {
    Rpmi(Arc<RpmiBus>),
    Doorbell {
        registers: MmioRegion,
        value: DoorbellValue,
    },
}

#[derive(Clone, Copy)]
enum DoorbellValue {
    U8(u8),
    U16(u16),
    U32(u32),
}

struct FastChannelDoorbell {
    range: PhysAddrRange,
    value: DoorbellValue,
}

struct FastChannelConfig {
    mode: FastChannelMode,
    region: PhysAddrRange,
    doorbell: Option<FastChannelDoorbell>,
}

impl FastChannelConfig {
    fn parse(data: &[u32]) -> Result<Self> {
        let &[
            flags,
            base_lo,
            base_hi,
            size_lo,
            size_hi,
            bell_lo,
            bell_hi,
            bell_value,
        ] = data
        else {
            return Err(Error::Io);
        };
        let mode = match flags & fast_channel::FAST_CHANNEL_MODE_MASK {
            mode if mode == FastChannelMode::Normal as u32 => FastChannelMode::Normal,
            mode if mode == FastChannelMode::Autonomous as u32 => FastChannelMode::Autonomous,
            _ => return Err(Error::InvalidParam),
        };
        let doorbell = if flags & fast_channel::DOORBELL_SUPPORTED != 0 {
            let address = join_u64(bell_lo, bell_hi);
            let value = match flags & fast_channel::DOORBELL_WIDTH_MASK {
                fast_channel::DOORBELL_WIDTH_8 => DoorbellValue::U8(bell_value as u8),
                fast_channel::DOORBELL_WIDTH_16 => DoorbellValue::U16(bell_value as u16),
                fast_channel::DOORBELL_WIDTH_32 => DoorbellValue::U32(bell_value),
                _ => return Err(Error::InvalidParam),
            };
            if !address.is_multiple_of(value.width() as u64) {
                return Err(Error::InvalidAddress);
            }
            let range = PhysAddrRange::from_start_len(PhysAddr::try_from(address)?, value.width())?;
            // Narrow doorbells are denied at 4-byte PMP granularity, trusting the
            // platform not to place S/U-mode registers in the same word.
            enclosing_pmp_word(range)?;
            Some(FastChannelDoorbell { range, value })
        } else {
            None
        };

        let base = join_u64(base_lo, base_hi);
        let size =
            usize::try_from(join_u64(size_lo, size_hi)).map_err(|_| Error::InvalidAddress)?;
        if !base.is_multiple_of(fast_channel::REGION_ALIGNMENT as u64)
            || size < fast_channel::PERFORMANCE_REQUEST_SIZE
            || !size.is_multiple_of(4)
        {
            return Err(Error::InvalidParam);
        }
        let region = PhysAddrRange::from_start_len(PhysAddr::try_from(base)?, size)?;
        Ok(Self {
            mode,
            region,
            doorbell,
        })
    }
}

impl DoorbellValue {
    const fn width(self) -> usize {
        match self {
            Self::U8(_) => 1,
            Self::U16(_) => 2,
            Self::U32(_) => 4,
        }
    }
}

impl FastChannelNotify {
    fn notify(&self) -> Result<()> {
        match self {
            Self::Rpmi(bus) => bus.notify(),
            Self::Doorbell { registers, value } => match value {
                DoorbellValue::U8(value) => registers.write(0, *value),
                DoorbellValue::U16(value) => registers.write(0, value.to_le()),
                DoorbellValue::U32(value) => registers.write(0, value.to_le()),
            },
        }
    }
}

impl RpmiCppc {
    /// Discovers RPMI CPPC support and initializes its optional fast-channel.
    pub(super) fn init(fdt: &DeviceTreeView<'_>, bus: Arc<RpmiBus>) -> Result<Option<Self>> {
        if bus
            .find_service_node(fdt, CPPC_COMPATIBLE, cppc::SERVICE_GROUP_ID)?
            .is_none()
        {
            return Ok(None);
        }
        let Some(version) = bus.probe_group(cppc::SERVICE_GROUP_ID)? else {
            return Ok(None);
        };
        if version_major(version) != service_group::STANDARD_VERSION_MAJOR {
            return Err(Error::NotSupported);
        }
        let mut harts = Self::discover_harts(&bus)?;
        let fast = match Self::discover_fast_channel(&bus, &mut harts) {
            Ok(fast) => fast,
            Err(error) => {
                warn!(
                    "CPPC: fast-channel unavailable, using RPMI requests: {:?}",
                    error
                );
                None
            }
        };
        info!(
            "CPPC: RPMI backend initialized for {} harts (fast-channel: {})",
            harts.iter().flatten().count(),
            fast.is_some()
        );
        Ok(Some(Self { bus, harts, fast }))
    }

    /// Returns the PMP-aligned private ranges acquired by this backend.
    pub(super) fn private_ranges(&self) -> impl Iterator<Item = PhysAddrRange> {
        let ranges = match &self.fast {
            Some(fast) => {
                let doorbell = match &fast.notify {
                    FastChannelNotify::Doorbell { registers, .. } => Some(
                        enclosing_pmp_word(registers.range())
                            .expect("doorbell PMP word validated during parse"),
                    ),
                    FastChannelNotify::Rpmi(_) => None,
                };
                [Some(fast.window.range()), doorbell]
            }
            None => [None, None],
        };
        ranges.into_iter().flatten()
    }

    fn target(&self, hart: HartId) -> Result<&ManagedHart> {
        self.harts[hart.index()].as_ref().ok_or(Error::NotSupported)
    }

    fn probe_register(bus: &RpmiBus, hart_id: u32, reg_id: u32) -> Result<Option<u32>> {
        let mut reply = [0u32; 2];
        match Self::cppc(bus, cppc::PROBE_REG, &[reg_id, hart_id], &mut reply) {
            Ok([0]) => Ok(None),
            Ok([width]) => Ok(Some(*width)),
            Ok(_) => Err(Error::Io),
            Err(Error::NotSupported) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl CppcBackend for RpmiCppc {
    fn probe(&self, hart: HartId, reg_id: u32) -> Result<Option<u32>> {
        let Ok(target) = self.target(hart) else {
            return Ok(None);
        };
        if let Some((slot, _)) = self
            .fast
            .as_ref()
            .and_then(|fast| fast.register_slot(reg_id))
        {
            return Ok(target.fast_widths[slot]);
        }
        Self::probe_register(&self.bus, target.id, reg_id)
    }

    fn read(&self, hart: HartId, reg_id: u32) -> Result<u64> {
        let target = self.target(hart)?;
        let mut reply = [0u32; 3];
        match Self::cppc(&self.bus, cppc::READ_REG, &[reg_id, target.id], &mut reply)? {
            &[lo, hi] => Ok(join_u64(lo, hi)),
            _ => Err(Error::Io),
        }
    }

    fn write(&self, hart: HartId, reg_id: u32, value: u64) -> Result<()> {
        let target = self.target(hart)?;
        if let Some(fast) = &self.fast
            && let Some((slot, offset)) = fast.register_slot(reg_id)
        {
            match target.fast_widths[slot] {
                None => return Err(Error::NotSupported),
                Some(32) => {}
                Some(_) => return Err(Error::Io),
            }
            fast.write(target.request_offset, offset, value as u32)?;
            io_barrier();
            fast.notify.notify()?;
            return Ok(());
        }
        let mut reply = [0u32; 1];
        match Self::cppc(
            &self.bus,
            cppc::WRITE_REG,
            &[reg_id, target.id, value as u32, (value >> 32) as u32],
            &mut reply,
        )? {
            [] => Ok(()),
            _ => Err(Error::Io),
        }
    }
}

impl FastChannel {
    fn register_slot(&self, reg_id: u32) -> Option<(usize, usize)> {
        match (self.mode, reg_id) {
            (FastChannelMode::Normal, register::DESIRED_PERFORMANCE) => {
                Some((0, fast_channel::PERFORMANCE_REQUEST_DESIRED_OFFSET))
            }
            (FastChannelMode::Autonomous, register::MIN_PERFORMANCE) => {
                Some((0, fast_channel::AUTONOMOUS_REQUEST_MINIMUM_OFFSET))
            }
            (FastChannelMode::Autonomous, register::MAX_PERFORMANCE) => {
                Some((1, fast_channel::AUTONOMOUS_REQUEST_MAXIMUM_OFFSET))
            }
            _ => None,
        }
    }

    fn write(&self, entry: usize, offset: usize, value: u32) -> Result<()> {
        if self.mode == FastChannelMode::Normal {
            self.window.write_u32(
                entry + fast_channel::PERFORMANCE_REQUEST_RESERVED_OFFSET,
                0u32,
            )?;
        }
        self.window.write_u32(entry + offset, value.to_le())
    }
}

impl RpmiCppc {
    // Reads the paginated RPMI hart list and maps each ID to a Runtime hart slot.
    fn discover_harts(bus: &RpmiBus) -> Result<Box<[Option<ManagedHart>]>> {
        let mut response = vec![0u32; bus.response_words()];
        let mut harts: Box<[_]> = HartId::all().map(|_| None).collect();
        let mut start = 0u32;
        loop {
            let data = Self::cppc(bus, cppc::GET_HART_LIST, &[start], &mut response)?;
            let page = HartListPage::from_data(data).ok_or(Error::Io)?;
            let returned = u32::try_from(page.ids.len()).map_err(|_| Error::Io)?;
            start = start.checked_add(returned).ok_or(Error::Io)?;
            for &raw in page.ids {
                let hart = match HartId::from_raw(usize::try_from(raw).map_err(|_| Error::Io)?) {
                    Ok(hart) => hart,
                    Err(Error::InvalidParam) => continue,
                    Err(error) => return Err(error),
                };
                harts[hart.index()] = Some(ManagedHart {
                    id: raw,
                    request_offset: 0,
                    fast_widths: [None; 2],
                });
            }
            if page.remaining == 0 {
                break;
            }
        }
        if harts.iter().all(Option::is_none) {
            return Err(Error::NotSupported);
        }
        Ok(harts)
    }

    // Queries the RPMI fast-channel layout, caches target register widths, and acquires windows.
    fn discover_fast_channel(
        bus: &Arc<RpmiBus>,
        harts: &mut [Option<ManagedHart>],
    ) -> Result<Option<FastChannel>> {
        let mut region_reply = [0u32; 9];
        let data = match Self::cppc(bus, cppc::GET_FAST_CHANNEL_REGION, &[], &mut region_reply) {
            Ok(data) => data,
            Err(Error::NotSupported) => return Ok(None),
            Err(error) => return Err(error),
        };
        let config = FastChannelConfig::parse(data)?;
        Self::bind_fast_channel_harts(bus, harts, config.mode, config.region.size())?;

        // Acquire the optional doorbell before shared memory so a doorbell failure
        // leaves no claimed shared-memory region behind on fallback.
        let notify = match config.doorbell {
            Some(doorbell) => FastChannelNotify::Doorbell {
                registers: MmioRegion::acquire_reported(doorbell.range)?,
                value: doorbell.value,
            },
            None => FastChannelNotify::Rpmi(bus.clone()),
        };
        let window = Shmem::acquire(config.region)?;
        Ok(Some(FastChannel {
            window,
            notify,
            mode: config.mode,
        }))
    }

    fn bind_fast_channel_harts(
        bus: &RpmiBus,
        harts: &mut [Option<ManagedHart>],
        mode: FastChannelMode,
        region_size: usize,
    ) -> Result<()> {
        let mut offset_reply = [0u32; 5];
        for target in harts.iter_mut().flatten() {
            let fields = Self::cppc(
                bus,
                cppc::GET_FAST_CHANNEL_OFFSET,
                &[target.id],
                &mut offset_reply,
            )?;
            let &[request_lo, request_hi, _, _] = fields else {
                return Err(Error::Io);
            };
            let offset = usize::try_from(join_u64(request_lo, request_hi))
                .map_err(|_| Error::InvalidAddress)?;
            if !offset.is_multiple_of(fast_channel::FAST_CHANNEL_ENTRY_ALIGNMENT) {
                return Err(Error::InvalidParam);
            }
            if offset > region_size - fast_channel::PERFORMANCE_REQUEST_SIZE {
                return Err(Error::BadRange);
            }
            target.request_offset = offset;
            target.fast_widths = match mode {
                FastChannelMode::Normal => [
                    Self::probe_register(bus, target.id, register::DESIRED_PERFORMANCE)?,
                    None,
                ],
                FastChannelMode::Autonomous => [
                    Self::probe_register(bus, target.id, register::MIN_PERFORMANCE)?,
                    Self::probe_register(bus, target.id, register::MAX_PERFORMANCE)?,
                ],
            };
        }
        Ok(())
    }

    fn cppc<'a>(
        bus: &RpmiBus,
        service: u8,
        request: &[u32],
        response: &'a mut [u32],
    ) -> Result<&'a [u32]> {
        bus.exchange_data(cppc::SERVICE_GROUP_ID, service, request, response)
    }
}

struct HartListPage<'a> {
    remaining: u32,
    ids: &'a [u32],
}

impl<'a> HartListPage<'a> {
    fn from_data(data: &'a [u32]) -> Option<Self> {
        let [remaining, returned, ids @ ..] = data else {
            return None;
        };
        if usize::try_from(*returned).ok()? != ids.len() || (*remaining != 0 && *returned == 0) {
            return None;
        }
        Some(Self {
            remaining: *remaining,
            ids,
        })
    }
}

fn join_u64(low: u32, high: u32) -> u64 {
    u64::from(low) | (u64::from(high) << 32)
}

fn enclosing_pmp_word(range: PhysAddrRange) -> Result<PhysAddrRange> {
    let start = range
        .start()
        .checked_align_down(PMP_GRANULARITY)
        .ok_or(Error::InvalidAddress)?;
    let word = PhysAddrRange::from_start_len(start, PMP_GRANULARITY)?;
    if !word.contains(range) {
        return Err(Error::InvalidAddress);
    }
    Ok(word)
}
