//! Per-hart SBI firmware PMU event counters.

use core::sync::atomic::{AtomicBool, Ordering};
use runtime::{
    hart::{HartId, PerHart, PerHartCell},
    rustsbi::SbiRet,
};
use sbi_spec::pmu::{firmware_event, flags::ConfigFlags};

/// Number of firmware-managed PMU counter slots per hart.
pub(super) const FIRMWARE_COUNTER_COUNT: usize = 16;

/// Standard SBI PMU firmware events (SBI v3.0 Section 11.5).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::sbi) enum FirmwareEvent {
    MisalignedLoad,
    MisalignedStore,
    AccessLoad,
    AccessStore,
    IllegalInsn,
    SetTimer,
    IpiSent,
    IpiReceived,
    FenceISent,
    FenceIReceived,
    SfenceVmaSent,
    SfenceVmaReceived,
    SfenceVmaAsidSent,
    SfenceVmaAsidReceived,
    HfenceGvmaSent,
    HfenceGvmaReceived,
    HfenceGvmaVmidSent,
    HfenceGvmaVmidReceived,
    HfenceVvmaSent,
    HfenceVvmaReceived,
    HfenceVvmaAsidSent,
    HfenceVvmaAsidReceived,
}

impl FirmwareEvent {
    pub(super) const fn from_code(code: u16) -> Option<Self> {
        match code as usize {
            firmware_event::MISALIGNED_LOAD => Some(Self::MisalignedLoad),
            firmware_event::MISALIGNED_STORE => Some(Self::MisalignedStore),
            firmware_event::ACCESS_LOAD => Some(Self::AccessLoad),
            firmware_event::ACCESS_STORE => Some(Self::AccessStore),
            firmware_event::ILLEGAL_INSN => Some(Self::IllegalInsn),
            firmware_event::SET_TIMER => Some(Self::SetTimer),
            firmware_event::IPI_SENT => Some(Self::IpiSent),
            firmware_event::IPI_RECEIVED => Some(Self::IpiReceived),
            firmware_event::FENCE_I_SENT => Some(Self::FenceISent),
            firmware_event::FENCE_I_RECEIVED => Some(Self::FenceIReceived),
            firmware_event::SFENCE_VMA_SENT => Some(Self::SfenceVmaSent),
            firmware_event::SFENCE_VMA_RECEIVED => Some(Self::SfenceVmaReceived),
            firmware_event::SFENCE_VMA_ASID_SENT => Some(Self::SfenceVmaAsidSent),
            firmware_event::SFENCE_VMA_ASID_RECEIVED => Some(Self::SfenceVmaAsidReceived),
            firmware_event::HFENCE_GVMA_SENT => Some(Self::HfenceGvmaSent),
            firmware_event::HFENCE_GVMA_RECEIVED => Some(Self::HfenceGvmaReceived),
            firmware_event::HFENCE_GVMA_VMID_SENT => Some(Self::HfenceGvmaVmidSent),
            firmware_event::HFENCE_GVMA_VMID_RECEIVED => Some(Self::HfenceGvmaVmidReceived),
            firmware_event::HFENCE_VVMA_SENT => Some(Self::HfenceVvmaSent),
            firmware_event::HFENCE_VVMA_RECEIVED => Some(Self::HfenceVvmaReceived),
            firmware_event::HFENCE_VVMA_ASID_SENT => Some(Self::HfenceVvmaAsidSent),
            firmware_event::HFENCE_VVMA_ASID_RECEIVED => Some(Self::HfenceVvmaAsidReceived),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct FirmwareCounter {
    event: Option<FirmwareEvent>,
    running: bool,
    value: u64,
}

impl FirmwareCounter {
    const fn new() -> Self {
        Self {
            event: None,
            running: false,
            value: 0,
        }
    }
}

struct FirmwareCounters {
    counters: [FirmwareCounter; FIRMWARE_COUNTER_COUNT],
    active_mask: u16,
}

impl FirmwareCounters {
    const fn new() -> Self {
        Self {
            counters: [FirmwareCounter::new(); FIRMWARE_COUNTER_COUNT],
            active_mask: 0,
        }
    }

    fn configure(
        &mut self,
        fw_base: usize,
        mut indices: impl Iterator<Item = usize>,
        event: FirmwareEvent,
        flags: ConfigFlags,
    ) -> Result<usize, SbiRet> {
        let (index, slot, new_event) = if flags.contains(ConfigFlags::SKIP_MATCH) {
            let index = indices.next().expect("validated non-empty counter mask");
            let slot = index
                .checked_sub(fw_base)
                .filter(|&slot| slot < FIRMWARE_COUNTER_COUNT)
                .ok_or_else(SbiRet::not_supported)?;
            if self.counters[slot].event.is_none() {
                return Err(SbiRet::invalid_param());
            }
            (index, slot, None)
        } else {
            let (index, slot) = indices
                .find_map(|index| {
                    let slot = index
                        .checked_sub(fw_base)
                        .filter(|&slot| slot < FIRMWARE_COUNTER_COUNT)?;
                    self.counters[slot].event.is_none().then_some((index, slot))
                })
                .ok_or_else(SbiRet::not_supported)?;
            (index, slot, Some(event))
        };

        let counter = &mut self.counters[slot];
        if let Some(fw_event) = new_event {
            counter.event = Some(fw_event);
        }
        if flags.contains(ConfigFlags::CLEAR_VALUE) {
            counter.value = 0;
        }
        if flags.contains(ConfigFlags::AUTO_START) {
            counter.running = true;
            self.active_mask |= 1u16 << slot;
        }
        Ok(index)
    }

    fn start(&mut self, slot: usize, initial_value: Option<u64>) -> Result<(), SbiRet> {
        let counter = &mut self.counters[slot];
        if counter.running {
            return Err(SbiRet::already_started());
        }
        if let Some(value) = initial_value {
            counter.value = value;
        }
        counter.running = true;
        self.active_mask |= 1u16 << slot;
        Ok(())
    }

    fn stop(&mut self, slot: usize, reset: bool) -> Result<(), SbiRet> {
        let counter = &mut self.counters[slot];
        if reset {
            counter.event = None;
        }
        if !counter.running {
            return Err(SbiRet::already_stopped());
        }
        counter.running = false;
        self.active_mask &= !(1u16 << slot);
        Ok(())
    }

    fn record(&mut self, event: FirmwareEvent, count: u64) {
        let mut active = self.active_mask;
        while active != 0 {
            let slot = active.trailing_zeros() as usize;
            active &= active - 1;
            let counter = &mut self.counters[slot];
            if counter.event == Some(event) {
                counter.value = counter.value.wrapping_add(count);
            }
        }
    }
}

pub(super) struct FirmwarePmu {
    per_hart: PerHartCell<FirmwareCounters>,
    active: PerHart<AtomicBool>,
}

impl FirmwarePmu {
    pub(super) fn new() -> Self {
        Self {
            per_hart: PerHartCell::new(|_| FirmwareCounters::new()),
            active: PerHart::new(|_| AtomicBool::new(false)),
        }
    }

    fn update<R>(&self, f: impl FnOnce(&mut FirmwareCounters) -> R) -> R {
        self.per_hart.with(|state| {
            let result = f(state);
            // Only the owning hart observes this flag. Update it under the
            // same IRQ guard, including after a partially successful range.
            self.active
                .get(HartId::current())
                .store(state.active_mask != 0, Ordering::Relaxed);
            result
        })
    }

    pub(super) fn configure(
        &self,
        fw_base: usize,
        indices: impl Iterator<Item = usize>,
        event: FirmwareEvent,
        flags: ConfigFlags,
    ) -> Result<usize, SbiRet> {
        self.update(|state| state.configure(fw_base, indices, event, flags))
    }

    pub(super) fn start_range(
        &self,
        slots: impl Iterator<Item = usize>,
        initial_value: Option<u64>,
    ) -> Result<(), SbiRet> {
        let mut slots = slots.peekable();
        if slots.peek().is_none() {
            return Ok(());
        }
        self.update(|state| {
            for slot in slots {
                state.start(slot, initial_value)?;
            }
            Ok(())
        })
    }

    pub(super) fn stop_range(
        &self,
        slots: impl Iterator<Item = usize>,
        reset: bool,
    ) -> Result<bool, SbiRet> {
        let mut slots = slots.peekable();
        if slots.peek().is_none() {
            return Ok(false);
        }
        self.update(|state| {
            let mut any_already_stopped = false;
            for slot in slots {
                match state.stop(slot, reset) {
                    Ok(()) => {}
                    Err(error) if error == SbiRet::already_stopped() => any_already_stopped = true,
                    Err(error) => return Err(error),
                }
            }
            Ok(any_already_stopped)
        })
    }

    #[inline]
    pub(super) fn read(&self, slot: usize) -> u64 {
        self.per_hart.with(|state| state.counters[slot].value)
    }

    #[inline(always)]
    pub(super) fn record(&self, event: FirmwareEvent, count: u64) {
        if self.active.get(HartId::current()).load(Ordering::Relaxed) {
            self.record_active(event, count);
        }
    }

    #[inline(never)]
    fn record_active(&self, event: FirmwareEvent, count: u64) {
        self.per_hart.with(|state| state.record(event, count));
    }

    pub(super) fn reset_current(&self) {
        self.update(|state| *state = FirmwareCounters::new());
    }
}
