//! Performance monitoring.
//!
//! # References
//!
//! - Specification: [RISC-V SBI PMU extension](https://docs.riscv.org/reference/sbi/v3.0/ext-pmu.html) —
//!   counter discovery, event configuration, and shared-memory operations.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, btree_map::Entry};
use alloc::vec::Vec;
use runtime::{
    FdtNode, Result,
    events::{Exception, TrapCounters},
    hart::{HartId, PerHart, Xlen},
    memory::{PhysAddr, PhysAddrRange, SupervisorMemory},
    pmu::{self, HardwareCounter},
    rustsbi::{Pmu, SbiRet},
};
use sbi_spec::binary::{CounterMask, SharedPtr};
use sbi_spec::pmu::*;
use spin::{Mutex, Once};

use super::features::{PrivilegedVersion, privileged_version, supervisor_xlen};
use crate::devicetree::property_rows;

mod handler;
pub(super) use handler::{
    PmuHandler, acknowledge_sse_overflow, set_overflow_handler, supports_sse_overflow,
};

// Keep the SBI constants' public usize type and check their 16-bit encoding at compile time.
macro_rules! firmware_event_code {
    ($name:ident) => {
        const {
            let code = sbi_spec::pmu::firmware_event::$name;
            assert!(code <= u16::MAX as usize);
            code as u16
        }
    };
}
pub(super) use firmware_event_code;

/// Maximum number of hardware performance counters supported.
const PMU_HARDWARE_COUNTER_MAX: usize = 32;
/// Maximum number of firmware-managed counters supported.
const PMU_FIRMWARE_COUNTER_MAX: usize = 16;
/// Marker value for inactive/invalid event indices.
const PMU_EVENT_IDX_INVALID: usize = usize::MAX;
/// First event index in the raw hardware event range.
const RAW_EVENT_BASE: u32 = (event_type::HARDWARE_RAW << 16) as u32;

/// Per-hart PMU records, published before platform discovery.
static PMU_STATES: Once<PerHart<Mutex<PmuState>>> = Once::new();

// A per-hart lock cannot serialize writes to mcycle or mcountinhibit.CY
// on cores that share the cycle counter.
static CYCLE_CONTROL: Mutex<()> = Mutex::new(());

fn lock_cycle_if_selected(base: usize, mask: usize) -> Option<spin::MutexGuard<'static, ()>> {
    (base == 0 && mask & 1 != 0).then(|| CYCLE_CONTROL.lock())
}

/// Creates one PMU record per enabled hart on the boot hart.
///
/// The caller must run this after Runtime publishes the hart topology and
/// before any SBI service observes PMU state.
pub(crate) fn init() {
    PMU_STATES.call_once(|| {
        PerHart::new(|_| Mutex::new(PmuState::new([0; PMU_HARDWARE_COUNTER_MAX])))
            .expect("failed to initialize per-hart PMU state")
    });
}

fn state(hart: HartId) -> &'static Mutex<PmuState> {
    PMU_STATES
        .get()
        .expect("BUG: PMU state used before initialization")
        .get(hart)
}

fn current_state() -> &'static Mutex<PmuState> {
    state(HartId::current().expect("BUG: current hart is not in the boot topology"))
}

pub(super) fn hardware_counter_mask(hart: HartId) -> u32 {
    state(hart).lock().mhpm_mask
}

/// Discovers controllable counters and publishes their widths on this hart.
///
/// # Safety
///
/// Run on `hart` in M-mode with its Runtime stack and trap entry active,
/// `MPRV` clear, and `mscratch` zero. Startup must own its counters and inhibit bits.
pub(super) unsafe fn init_current(hart: HartId) -> Result<()> {
    let widths = {
        let _cycle = CYCLE_CONTROL.lock();
        // SAFETY: The caller supplies trap recovery and owns the local counters.
        // CYCLE_CONTROL serializes the CY probe with other harts' probes and SBI calls.
        unsafe { runtime::hart::detect_performance_counters()? }
    };
    let mut state = state(hart).lock();
    state.reset(widths);
    state.sse_overflow_supported.get_or_insert_with(|| {
        runtime::sse::with_local(|context| context.can_receive_pmu_overflow())
    });
    Ok(())
}

/// Resets the current hart's PMU state before a non-retentive resume.
///
/// Pending IPIs and fence requests remain valid across suspend/resume.
pub(crate) fn reset_current() {
    let hart = HartId::current().expect("BUG: current hart is not in the boot topology");
    if privileged_version(hart) >= PrivilegedVersion::Version1_11 {
        // SAFETY: Resume owns the programmable counters before returning to S-mode.
        unsafe { pmu::inhibit_programmable() };
        reset_overflow_state();
    }
    let mut state = state(hart).lock();
    let widths = state.widths;
    state.reset(widths);
}

/// Platform-specific hardware counter overflow control hooks.
pub(crate) trait PmuOverflowControl: Send + Sync {
    /// Clears all hardware counter overflow and interrupt-enable bits on the current hart.
    fn reset_all(&self) {}
    /// Prepares `counter` for overflow interrupt delivery before starting it.
    fn prepare_start(&self, _counter: HardwareCounter) {}
    /// Disables overflow interrupt delivery for `counter` when stopped or reconfigured.
    fn disable_interrupt(&self, _counter: HardwareCounter) {}
}

struct NoopOverflowControl;

impl PmuOverflowControl for NoopOverflowControl {}

/// Clears hardware overflow state on platforms with custom overflow control.
pub(crate) fn reset_overflow_state() {
    if let Some(pmu) = super::pmu() {
        pmu.overflow_control.reset_all();
    }
}

/// PMU state for hardware and firmware performance counters.
#[repr(C)]
pub struct PmuState {
    /// Whether this hart implements the standard overflow flags.
    sscofpmf: Option<bool>,
    active_event: [usize; PMU_HARDWARE_COUNTER_MAX + PMU_FIRMWARE_COUNTER_MAX],
    /// Bitmap of active firmware counters, with one bit per counter.
    fw_counter_state: usize,
    /// Values of firmware-managed counters.
    fw_counter: [u64; PMU_FIRMWARE_COUNTER_MAX],
    /// Advertised hardware counters, one bit per CSR offset.
    mhpm_mask: u32,
    widths: [u8; PMU_HARDWARE_COUNTER_MAX],
    /// Counters whose event selectors must be reprogrammed before they can start.
    event_config_failed: u32,
    hw_counters_num: usize,
    /// Whether this hart can deliver PMU overflow through SSE.
    sse_overflow_supported: Option<bool>,
    /// Handling mode for this hart's PMU overflow interrupt.
    overflow_handler: handler::PmuHandler,
}

impl PmuState {
    fn reset(&mut self, widths: [u8; PMU_HARDWARE_COUNTER_MAX]) {
        let mut next = Self::new(widths);
        next.sscofpmf = Some(self.sscofpmf.unwrap_or_else(pmu::has_sscofpmf));
        next.event_config_failed = self.event_config_failed & next.mhpm_mask;
        next.sse_overflow_supported = self.sse_overflow_supported;
        next.overflow_handler = self.overflow_handler;
        *self = next;
    }

    fn new(widths: [u8; PMU_HARDWARE_COUNTER_MAX]) -> Self {
        let mhpm_mask = widths.iter().enumerate().fold(0, |mask, (idx, &width)| {
            mask | (u32::from(width != 0) << idx)
        });
        // Keep gaps in the CSR address range so hardware indices match the
        // device-tree counter bitmap. Firmware counters follow the last hardware slot.
        let hw_counters_num = 32 - mhpm_mask.leading_zeros() as usize;

        let mut active_event =
            [PMU_EVENT_IDX_INVALID; PMU_HARDWARE_COUNTER_MAX + PMU_FIRMWARE_COUNTER_MAX];
        // Fixed counters have architectural event assignments.
        if widths[0] != 0 {
            active_event[0] = hardware_event::CPU_CYCLES;
        }
        if widths[2] != 0 {
            active_event[2] = hardware_event::INSTRUCTIONS;
        }

        Self {
            sscofpmf: None,
            active_event,
            fw_counter_state: 0,
            fw_counter: [0; PMU_FIRMWARE_COUNTER_MAX],
            mhpm_mask,
            widths,
            event_config_failed: 0,
            hw_counters_num,
            sse_overflow_supported: None,
            overflow_handler: handler::PmuHandler::SupervisorTrap,
        }
    }

    fn uses_sse_overflow_handler(&self) -> bool {
        matches!(self.overflow_handler, handler::PmuHandler::Sse)
    }

    /// Returns the first firmware counter index.
    ///
    /// Lower indices can correspond to unimplemented hardware counters.
    #[inline(always)]
    pub fn get_hw_counter_num(&self) -> usize {
        self.hw_counters_num
    }

    /// Returns the upper bound on logical counter indices, including hardware gaps.
    #[inline(always)]
    pub fn get_total_counters_num(&self) -> usize {
        self.hw_counters_num + PMU_FIRMWARE_COUNTER_MAX
    }

    /// Returns the implemented hardware counter selected by its logical index.
    ///
    /// Prototyper assigns indices by CSR offset from `mcycle`.
    /// Index 1 is unused because `time` has no machine counter CSR.
    #[inline]
    fn hardware_counter(&self, counter_idx: usize) -> Option<HardwareCounter> {
        if counter_idx >= PMU_HARDWARE_COUNTER_MAX || self.widths[counter_idx] == 0 {
            return None;
        }
        HardwareCounter::new(counter_idx as u16)
    }

    fn counter_indices(
        &self,
        mask: CounterMask,
    ) -> Option<impl Iterator<Item = usize> + Clone + use<>> {
        let (mut bits, base) = mask.into_inner();
        let last = base.checked_add(bits.checked_ilog2()? as usize)?;
        if last >= self.get_total_counters_num() {
            return None;
        }
        let indices = core::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let index = base + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            Some(index)
        });
        // Reject a mask containing a hardware gap before any earlier counter changes.
        indices
            .clone()
            .all(|idx| idx >= self.hw_counters_num || self.hardware_counter(idx).is_some())
            .then_some(indices)
    }

    /// Returns the value of a firmware counter.
    #[inline]
    pub fn get_fw_counter(&self, counter_idx: usize) -> Option<u64> {
        let fw_idx = counter_idx.checked_sub(self.hw_counters_num)?;
        self.fw_counter.get(fw_idx).copied()
    }

    /// Starts a firmware counter, optionally setting its initial value.
    #[inline]
    fn start_fw_counter(
        &mut self,
        counter_idx: usize,
        initial_value: u64,
        is_update_value: bool,
    ) -> Result<(), StartCounterErr> {
        if counter_idx < self.hw_counters_num || counter_idx >= self.get_total_counters_num() {
            return Err(StartCounterErr::OffsetInvalid);
        }
        let fw_idx = counter_idx - self.hw_counters_num;

        if self.fw_counter_state & (1 << fw_idx) != 0 {
            return Err(StartCounterErr::AlreadyStart);
        }

        if is_update_value {
            self.fw_counter[fw_idx] = initial_value;
        }
        self.fw_counter_state |= 1 << fw_idx;
        Ok(())
    }

    /// Stops a firmware counter and optionally clears its event binding.
    #[inline]
    fn stop_fw_counter(
        &mut self,
        counter_idx: usize,
        is_reset: bool,
    ) -> Result<(), StopCounterErr> {
        if counter_idx < self.hw_counters_num || counter_idx >= self.get_total_counters_num() {
            return Err(StopCounterErr::OffsetInvalid);
        }
        let fw_idx = counter_idx - self.hw_counters_num;

        if is_reset {
            self.active_event[counter_idx] = PMU_EVENT_IDX_INVALID;
        }
        if self.fw_counter_state & (1 << fw_idx) == 0 {
            return Err(StopCounterErr::AlreadyStop);
        }
        self.fw_counter_state &= !(1 << fw_idx);
        Ok(())
    }

    #[inline]
    pub fn is_firmware_event_start(&self, counter_idx: usize) -> bool {
        if counter_idx < self.hw_counters_num || counter_idx >= self.get_total_counters_num() {
            return false;
        }
        let fw_idx = counter_idx - self.hw_counters_num;
        self.fw_counter_state & (1 << fw_idx) != 0
    }

    fn start_hw_counter(
        &self,
        counter: HardwareCounter,
        new_value: u64,
        is_update_value: bool,
        overflow_control: &dyn PmuOverflowControl,
    ) -> Result<(), StartCounterErr> {
        if !pmu::is_inhibited(counter) {
            return Err(StartCounterErr::AlreadyStart);
        }

        if let HardwareCounter::Hpm(counter) = counter
            && self.sscofpmf == Some(true)
        {
            // SAFETY: The SBI trap provides recovery and the PMU lock owns the inhibited selector.
            unsafe { pmu::clear_overflow_flag(counter) }.map_err(StartCounterErr::Hardware)?;
        }
        if is_update_value {
            write_mhpmcounter(counter, new_value);
        }

        overflow_control.prepare_start(counter);
        set_counter_inhibited(counter, false).map_err(StartCounterErr::Hardware)
    }

    fn stop_hw_counter(
        &mut self,
        counter: HardwareCounter,
        reset: bool,
        overflow_control: &dyn PmuOverflowControl,
    ) -> Result<(), StopCounterErr> {
        let index = usize::from(counter.index());
        let mask = 1u32 << index;
        let already_stopped = pmu::is_inhibited(counter);
        if !already_stopped {
            set_counter_inhibited(counter, true).map_err(StopCounterErr::Hardware)?;
            overflow_control.disable_interrupt(counter);
        } else if reset {
            overflow_control.disable_interrupt(counter);
        }
        // Fixed counters retain their architectural event assignments.
        if reset && let HardwareCounter::Hpm(hpm) = counter {
            self.active_event[index] = PMU_EVENT_IDX_INVALID;
            // SAFETY: The counter is stopped and its hart's PMU lock excludes
            // concurrent selector updates until both RV32 halves are written.
            if let Err(error) = unsafe { pmu::write_event(hpm, 0) } {
                self.event_config_failed |= mask;
                return Err(StopCounterErr::Hardware(error));
            }
            self.event_config_failed &= !mask;
        }
        if already_stopped {
            Err(StopCounterErr::AlreadyStop)
        } else {
            Ok(())
        }
    }
}

/// Owned PMU event tables parsed from the boot device tree.
#[derive(Default)]
pub(crate) struct EventMappings {
    event_to_mhpmevent: BTreeMap<u32, u64>,
    event_to_mhpmcounter: Vec<EventToCounterMap>,
    raw_event_to_mhpmcounter: Vec<RawEventToCounterMap>,
}

impl EventMappings {
    fn insert_event_to_mhpmevent(&mut self, event: u32, mhpmevent: u64) {
        match self.event_to_mhpmevent.entry(event) {
            Entry::Occupied(entry) => error!(
                "Try to map event:0x{:08x} to mhpmevent:0x{:016x}, but the event has been mapped to mhpmevent:{}, please check the device tree file",
                event,
                mhpmevent,
                entry.get()
            ),
            Entry::Vacant(entry) => {
                entry.insert(mhpmevent);
            }
        }
    }

    fn insert_event_to_mhpmcounter(&mut self, event_to_counter: EventToCounterMap) {
        if event_to_counter.event_start_idx > event_to_counter.event_end_idx
            || event_to_counter.event_end_idx >= RAW_EVENT_BASE
        {
            error!(
                "Ignoring event-to-mhpmcounters range {:?}: not a general or cache event range, please check the device tree file",
                event_to_counter
            );
            return;
        }

        for event_to_mhpmcounter in &self.event_to_mhpmcounter {
            if event_to_mhpmcounter.is_overlap(&event_to_counter) {
                error!(
                    "The mapping of event_to_mhpmcounter {:?} and {:?} overlap, please check the device tree file",
                    event_to_mhpmcounter, event_to_counter
                );
                return;
            }
        }
        self.event_to_mhpmcounter.push(event_to_counter);
    }

    fn insert_raw_event_to_mhpmcounter(&mut self, raw_event_to_counter: RawEventToCounterMap) {
        for raw_event_to_mhpmcounter in &self.raw_event_to_mhpmcounter {
            if raw_event_to_mhpmcounter.is_overlap(&raw_event_to_counter) {
                error!(
                    "The mapping of raw_event_to_mhpmcounter {:?} and {:?} overlap, please check the device tree file",
                    raw_event_to_mhpmcounter, raw_event_to_counter
                );
                return;
            }
        }
        self.raw_event_to_mhpmcounter.push(raw_event_to_counter);
    }

    /// Returns whether a counter-map range covers `event_idx`.
    fn contains_event_counter(&self, event_idx: u32) -> bool {
        self.event_to_mhpmcounter
            .iter()
            .any(|map| map.have_event(event_idx))
    }

    /// Returns whether a raw counter-map row matches `event_data`.
    fn contains_raw_event_counter(&self, event_data: u64) -> bool {
        self.raw_event_to_mhpmcounter
            .iter()
            .any(|map| map.have_event(event_data))
    }
}

pub struct SbiPmu {
    event_mappings: EventMappings,
    supervisor_memory: &'static SupervisorMemory,
    overflow_control: Box<dyn PmuOverflowControl>,
}

impl SbiPmu {
    pub(crate) fn new(
        supervisor_memory: &'static SupervisorMemory,
        event_mappings: EventMappings,
        overflow_control: Option<Box<dyn PmuOverflowControl>>,
    ) -> Self {
        let overflow_control = if let Some(overflow_control) = overflow_control {
            overflow_control
        } else {
            Box::new(NoopOverflowControl)
        };

        Self {
            event_mappings,
            supervisor_memory,
            overflow_control,
        }
    }
}

/// An adapter that records Runtime trap events in firmware PMU counters.
struct RuntimeTrapCounters;

static RUNTIME_TRAP_COUNTERS: RuntimeTrapCounters = RuntimeTrapCounters;

impl TrapCounters for RuntimeTrapCounters {
    fn record(&self, exception: Exception) {
        let event = match exception {
            Exception::IllegalInstruction => firmware_event_code!(ILLEGAL_INSN),
            Exception::LoadMisaligned => firmware_event_code!(MISALIGNED_LOAD),
            Exception::StoreMisaligned => firmware_event_code!(MISALIGNED_STORE),
            Exception::LoadAccess => firmware_event_code!(ACCESS_LOAD),
            Exception::StoreAccess => firmware_event_code!(ACCESS_STORE),
            _ => return,
        };
        pmu_firmware_counter_increment(event);
    }

    fn record_supervisor_ipi(&self) {
        pmu_firmware_counter_increment(firmware_event_code!(IPI_RECEIVED));
    }
}

/// Returns the firmware PMU counter sink for Runtime trap events.
pub(crate) fn runtime_counters() -> &'static dyn TrapCounters {
    &RUNTIME_TRAP_COUNTERS
}

impl Pmu for SbiPmu {
    /// Returns the size of the counter index space, including gaps in the hardware CSR range.
    #[inline]
    fn num_counters(&self) -> usize {
        current_state().lock().get_total_counters_num()
    }

    /// Returns a counter's CSR, encoded width, and type (SBI PMU function 1).
    #[inline]
    fn counter_get_info(&self, counter_idx: usize) -> SbiRet {
        let hart = HartId::current().expect("BUG: current hart exceeds Runtime capacity");
        let pmu_state = state(hart).lock();
        if counter_idx >= pmu_state.get_total_counters_num() {
            return SbiRet::invalid_param();
        }
        let info = if counter_idx < pmu_state.get_hw_counter_num() {
            let Some(counter) = pmu_state.hardware_counter(counter_idx) else {
                return SbiRet::invalid_param();
            };
            CounterInfo::hardware(counter.user_csr(), pmu_state.widths[counter_idx])
        } else {
            CounterInfo::firmware()
        };
        match supervisor_xlen(hart) {
            Some(Xlen::X32) => SbiRet::success(info.bits32() as usize),
            Some(Xlen::X64) => SbiRet::success(info.bits()),
            None => SbiRet::failed(),
        }
    }

    /// Finds and configures a matching counter (SBI PMU function 2).
    #[inline]
    fn counter_config_matching(
        &self,
        counter_idx_base: usize,
        counter_idx_mask: usize,
        config_flags: usize,
        event_idx: usize,
        event_data: u64,
    ) -> SbiRet {
        let flags = match flags::ConfigFlags::from_bits(config_flags) {
            Some(flags) => flags,
            None => return SbiRet::invalid_param(), // Reserved bits are set.
        };

        let event = EventIdx::from_bits(event_idx);
        let mut pmu_state = current_state().lock();
        let _cycle = lock_cycle_if_selected(counter_idx_base, counter_idx_mask);
        let mask = CounterMask::from_mask_base(counter_idx_mask, counter_idx_base);
        let Some(mut counters) = pmu_state.counter_indices(mask) else {
            return SbiRet::invalid_param();
        };
        if let Err(error) = validate_event(event) {
            return error;
        }

        let skip_match = flags.contains(flags::ConfigFlags::SKIP_MATCH);
        let counter_idx = if skip_match {
            let index = counters.next().expect("validated nonempty counter mask");
            if event.is_firmware() != (index >= pmu_state.hw_counters_num) {
                return SbiRet::not_supported();
            }
            if pmu_state.active_event[index] == PMU_EVENT_IDX_INVALID {
                return SbiRet::invalid_param();
            }
            index
        } else {
            let result = if event.is_firmware() {
                self.find_firmware_counter(counters, &pmu_state)
            } else {
                self.find_hardware_counter(counters, event, event_data, &mut pmu_state)
            };
            match result {
                Ok(index) => index,
                Err(error) => return error,
            }
        };

        if let Err(error) = configure_counter(
            &mut pmu_state,
            counter_idx,
            event,
            flags,
            self.overflow_control.as_ref(),
        ) {
            return error;
        }
        if !skip_match {
            pmu_state.active_event[counter_idx] = event_idx;
        }
        SbiRet::success(counter_idx)
    }

    /// Starts one or more counters (SBI PMU function 3).
    #[inline]
    fn counter_start(
        &self,
        counter_idx_base: usize,
        counter_idx_mask: usize,
        start_flags: usize,
        initial_value: u64,
    ) -> SbiRet {
        let flags = match flags::StartFlags::from_bits(start_flags) {
            Some(flags) => flags,
            None => return SbiRet::invalid_param(),
        };

        let mut pmu_state = current_state().lock();
        let _cycle = lock_cycle_if_selected(counter_idx_base, counter_idx_mask);
        let is_update_value = flags.contains(flags::StartFlags::INIT_VALUE);

        let mask = CounterMask::from_mask_base(counter_idx_mask, counter_idx_base);
        let Some(counters) = pmu_state.counter_indices(mask) else {
            return SbiRet::invalid_param();
        };

        if flags.contains(flags::StartFlags::INIT_SNAPSHOT) {
            return SbiRet::no_shmem();
        }

        for counter_idx in counters {
            if counter_idx < pmu_state.hw_counters_num
                && pmu_state.event_config_failed & (1u32 << counter_idx) != 0
            {
                return SbiRet::failed();
            }
            let start_result = if counter_idx >= pmu_state.get_hw_counter_num() {
                pmu_state.start_fw_counter(counter_idx, initial_value, is_update_value)
            } else {
                match pmu_state.hardware_counter(counter_idx) {
                    Some(counter) => pmu_state.start_hw_counter(
                        counter,
                        initial_value,
                        is_update_value,
                        self.overflow_control.as_ref(),
                    ),
                    None => Err(StartCounterErr::OffsetInvalid),
                }
            };
            match start_result {
                Ok(_) => {}
                Err(StartCounterErr::AlreadyStart) => {
                    return SbiRet::already_started();
                }
                Err(StartCounterErr::OffsetInvalid) => {
                    return SbiRet::invalid_param();
                }
                Err(StartCounterErr::Hardware(error)) => return error.into(),
            }
        }
        SbiRet::success(0)
    }

    /// Stops one or more counters (SBI PMU function 4).
    #[inline]
    fn counter_stop(
        &self,
        counter_idx_base: usize,
        counter_idx_mask: usize,
        stop_flags: usize,
    ) -> SbiRet {
        let flags = match flags::StopFlags::from_bits(stop_flags) {
            Some(flags) => flags,
            None => return SbiRet::invalid_param(),
        };

        let mut pmu_state = current_state().lock();
        let _cycle = lock_cycle_if_selected(counter_idx_base, counter_idx_mask);
        let is_reset = flags.contains(flags::StopFlags::RESET);

        let mask = CounterMask::from_mask_base(counter_idx_mask, counter_idx_base);
        let Some(counters) = pmu_state.counter_indices(mask) else {
            return SbiRet::invalid_param();
        };

        if flags.contains(flags::StopFlags::TAKE_SNAPSHOT) {
            return SbiRet::no_shmem();
        }

        let mut result = SbiRet::success(0);
        for counter_idx in counters {
            let stop_result = if counter_idx >= pmu_state.get_hw_counter_num() {
                pmu_state.stop_fw_counter(counter_idx, is_reset)
            } else {
                let Some(counter) = pmu_state.hardware_counter(counter_idx) else {
                    return SbiRet::invalid_param();
                };
                pmu_state.stop_hw_counter(counter, is_reset, self.overflow_control.as_ref())
            };
            match stop_result {
                Ok(()) => {}
                Err(StopCounterErr::OffsetInvalid) => return SbiRet::invalid_param(),
                Err(StopCounterErr::AlreadyStop) => result = SbiRet::already_stopped(),
                Err(StopCounterErr::Hardware(error)) => return error.into(),
            }
        }
        result
    }

    /// Reads a firmware counter (SBI PMU function 5).
    #[inline]
    fn counter_fw_read(&self, counter_idx: usize) -> SbiRet {
        match current_state().lock().get_fw_counter(counter_idx) {
            Some(value) => SbiRet::success(value as usize),
            None => SbiRet::invalid_param(),
        }
    }

    /// Reads a firmware counter's high bits (SBI PMU function 6).
    #[inline]
    fn counter_fw_read_hi(&self, counter_idx: usize) -> SbiRet {
        let hart = HartId::current().expect("BUG: current hart exceeds Runtime capacity");
        let Some(value) = state(hart).lock().get_fw_counter(counter_idx) else {
            return SbiRet::invalid_param();
        };
        match supervisor_xlen(hart) {
            Some(Xlen::X32) => SbiRet::success((value >> 32) as usize),
            Some(Xlen::X64) => SbiRet::success(0),
            None => SbiRet::failed(),
        }
    }

    fn event_get_info(
        &self,
        shmem: SharedPtr<&mut [EventInfo]>,
        num_entries: usize,
        flags: usize,
    ) -> SbiRet {
        // flags is reserved for further use and must be zero
        if flags != 0 {
            return SbiRet::invalid_param();
        }

        let shmem_start = shmem.phys_addr_lo();
        // The shmem_start must be 16-byte aligned (i.e. size of EventInfo)
        if num_entries == 0 || !shmem_start.is_multiple_of(EventInfo::SIZE) {
            return SbiRet::invalid_param();
        }

        // Simply fail if the upper 32bits of the physical address is non-zero on RV32
        if shmem.phys_addr_hi() != 0 {
            return SbiRet::invalid_address();
        }

        let Some(shmem_size) = num_entries.checked_mul(EventInfo::SIZE) else {
            return SbiRet::invalid_param();
        };

        let Ok(range) = PhysAddrRange::from_start_len(shmem_start.into(), shmem_size) else {
            return SbiRet::invalid_address();
        };
        if self.supervisor_memory.check_range(range).is_err() {
            return SbiRet::invalid_address();
        }

        let mut entry_buf = [0u8; EventInfo::SIZE];
        for index in 0..num_entries {
            let entry_address = shmem_start + index * EventInfo::SIZE;
            let phy_addr = PhysAddr::new(entry_address);

            if self
                .supervisor_memory
                .read(phy_addr, &mut entry_buf)
                .is_err()
            {
                return SbiRet::invalid_address();
            }

            let mut info = EventInfo::from_ne_bytes(entry_buf);
            let raw_event_idx = info.event_index() as usize;
            let event_idx = EventIdx::from_bits(raw_event_idx);

            if raw_event_idx & EventIdx::MBZ_MASK != 0 {
                return SbiRet::invalid_param();
            }

            let event_mappings = &self.event_mappings;
            let is_supported = match event_idx.event_type() {
                event_type::HARDWARE_GENERAL => {
                    event_idx.is_fixed_event()
                        || event_mappings.contains_event_counter(raw_event_idx as u32)
                }
                event_type::HARDWARE_CACHE => {
                    event_mappings.contains_event_counter(raw_event_idx as u32)
                }
                event_type::HARDWARE_RAW | event_type::HARDWARE_RAW_V2 => {
                    event_idx.event_code() == 0
                        && event_mappings.contains_raw_event_counter(info.event_data())
                }
                event_type::FIRMWARE => {
                    event_idx.event_code() <= firmware_event_code!(HFENCE_VVMA_ASID_RECEIVED)
                }
                _ => false,
            };

            info.set_output(is_supported);

            let output_addr = PhysAddr::new(entry_address + EventInfo::OUTPUT_OFFSET);
            if self
                .supervisor_memory
                .write(output_addr, &info.output_ne_bytes())
                .is_err()
            {
                return SbiRet::invalid_address();
            }
        }

        SbiRet::success(0)
    }
}

impl SbiPmu {
    fn find_firmware_counter(
        &self,
        mut counters: impl Iterator<Item = usize>,
        pmu_state: &PmuState,
    ) -> Result<usize, SbiRet> {
        counters
            .find(|&index| {
                index >= pmu_state.hw_counters_num
                    && pmu_state.active_event[index] == PMU_EVENT_IDX_INVALID
            })
            .ok_or_else(SbiRet::not_supported)
    }

    fn find_hardware_counter(
        &self,
        mut counters: impl Iterator<Item = usize> + Clone,
        event: EventIdx,
        event_data: u64,
        pmu_state: &mut PmuState,
    ) -> Result<usize, SbiRet> {
        let event_mappings = &self.event_mappings;
        let mask = if event.is_raw() {
            event_mappings
                .raw_event_to_mhpmcounter
                .iter()
                .find(|mapping| mapping.have_event(event_data))
                .map(RawEventToCounterMap::get_counter_mask)
        } else {
            event_mappings
                .event_to_mhpmcounter
                .iter()
                .find(|mapping| mapping.have_event(event.bits() as u32))
                .map(EventToCounterMap::get_counter_mask)
        }
        .unwrap_or(0);
        for counter_idx in counters.clone() {
            let Some(HardwareCounter::Hpm(counter)) = pmu_state.hardware_counter(counter_idx)
            else {
                continue;
            };
            if mask & (1u32 << counter_idx) == 0
                || pmu_state.active_event[counter_idx] != PMU_EVENT_IDX_INVALID
            {
                continue;
            }
            if !pmu::is_inhibited(HardwareCounter::Hpm(counter)) {
                continue;
            }

            let value = self.hardware_event_value(event, event_data)?;
            // SAFETY: The inhibit check above and the hart's PMU lock keep this
            // counter stopped while Runtime writes its event selector.
            if let Err(error) = unsafe { pmu::write_event(counter, value) } {
                pmu_state.event_config_failed |= 1u32 << counter_idx;
                return Err(SbiRet::from(error));
            }
            pmu_state.event_config_failed &= !(1u32 << counter_idx);
            self.overflow_control
                .disable_interrupt(HardwareCounter::Hpm(counter));
            return Ok(counter_idx);
        }
        // Fixed counters have architectural event assignments even without a DT mapping.
        let fixed = match event.bits() {
            hardware_event::CPU_CYCLES => HardwareCounter::Cycle,
            hardware_event::INSTRUCTIONS => HardwareCounter::InstructionsRetired,
            _ => return Err(SbiRet::not_supported()),
        };
        let index = counters
            .find(|&idx| pmu_state.hardware_counter(idx) == Some(fixed))
            .filter(|_| pmu::is_inhibited(fixed))
            .ok_or_else(SbiRet::not_supported)?;
        self.overflow_control.disable_interrupt(fixed);
        Ok(index)
    }

    fn hardware_event_value(&self, event: EventIdx, event_data: u64) -> Result<u64, SbiRet> {
        let event_mappings = &self.event_mappings;
        if event.is_raw() {
            // SBI leaves the upper 16 bits (raw) or 8 bits (raw v2) of a
            // 64-bit selector under firmware control.
            let mask = if event.event_type() == event_type::HARDWARE_RAW {
                u64::MAX >> 16
            } else {
                u64::MAX >> 8
            };
            Ok(event_data & mask)
        } else if event_mappings.event_to_mhpmevent.is_empty() {
            // Platforms may use the event index itself as the selector for general and cache events.
            Ok(event.bits() as u64)
        } else {
            event_mappings
                .event_to_mhpmevent
                .get(&(event.bits() as u32))
                .copied()
                .ok_or_else(SbiRet::not_supported)
        }
    }
}

/// Configures a counter to monitor an event based on the given flags.
#[inline]
fn configure_counter(
    pmu_state: &mut PmuState,
    counter_idx: usize,
    event: EventIdx,
    flags: flags::ConfigFlags,
    overflow_control: &dyn PmuOverflowControl,
) -> Result<(), SbiRet> {
    let auto_start = flags.contains(flags::ConfigFlags::AUTO_START);
    let clear_value = flags.contains(flags::ConfigFlags::CLEAR_VALUE);
    if event.is_firmware() {
        let firmware_event_idx = counter_idx - pmu_state.hw_counters_num;
        if firmware_event_idx >= PMU_FIRMWARE_COUNTER_MAX {
            return Err(SbiRet::invalid_param());
        }
        if clear_value {
            pmu_state.fw_counter[firmware_event_idx] = 0;
        }
        if auto_start {
            pmu_state.fw_counter_state |= 1 << firmware_event_idx;
        }
    } else {
        let Some(counter) = pmu_state.hardware_counter(counter_idx) else {
            return Err(SbiRet::invalid_param());
        };
        if auto_start {
            pmu_state
                .start_hw_counter(counter, 0, clear_value, overflow_control)
                .map_err(|_| SbiRet::not_supported())?;
        } else if clear_value {
            write_mhpmcounter(counter, 0);
        }
    }
    Ok(())
}

fn write_mhpmcounter(counter: HardwareCounter, value: u64) {
    // SAFETY: The hart's PMU lock protects its counter. Any SBI request
    // selecting mcycle also holds CYCLE_CONTROL across the whole operation.
    unsafe { pmu::write_counter(counter, value) };
}

/// Failure to start a performance counter.
enum StartCounterErr {
    OffsetInvalid,
    AlreadyStart,
    Hardware(runtime::Error),
}

fn set_counter_inhibited(counter: HardwareCounter, inhibited: bool) -> Result<()> {
    // SAFETY: The PMU lock covers this hart and CYCLE_CONTROL serializes CY
    // updates with requests on harts that may share the cycle counter.
    unsafe { pmu::set_inhibited(counter, inhibited) }
}

/// Failure to stop a performance counter.
enum StopCounterErr {
    OffsetInvalid,
    AlreadyStop,
    Hardware(runtime::Error),
}

#[inline]
fn validate_event(event: EventIdx) -> Result<(), SbiRet> {
    // The event_idx reserved bits [XLEN:20] must be zero
    if event.bits() & EventIdx::MBZ_MASK != 0 {
        return Err(SbiRet::invalid_param());
    }

    let event_code = event.event_code();
    let valid = match event.event_type() {
        event_type::HARDWARE_GENERAL => (hardware_event::CPU_CYCLES
            ..=hardware_event::REF_CPU_CYCLES)
            .contains(&usize::from(event_code)),
        event_type::HARDWARE_CACHE => {
            event.cache_id() <= cache_event::NODE
                && event.cache_op_id() <= cache_operation::PREFETCH
        }
        event_type::HARDWARE_RAW | event_type::HARDWARE_RAW_V2 => event_code == 0,
        // Codes 256..=65535 designate implementation-specific and platform events.
        event_type::FIRMWARE if event_code >= 256 => return Err(SbiRet::not_supported()),
        event_type::FIRMWARE => event_code <= firmware_event_code!(HFENCE_VVMA_ASID_RECEIVED),
        _ => false,
    };
    valid.then_some(()).ok_or_else(SbiRet::invalid_param)
}

/// A mapping from an event-code range to supported hardware counters.
#[derive(Debug)]
pub struct EventToCounterMap {
    counters_mask: u32,   // Bitmask of supported counters
    event_start_idx: u32, // Start of event code range
    event_end_idx: u32,   // End of event code range
}

impl EventToCounterMap {
    pub fn new(counters_mask: u32, event_start_idx: u32, event_end_idx: u32) -> Self {
        Self {
            counters_mask,
            event_start_idx,
            event_end_idx,
        }
    }

    #[inline]
    pub const fn have_event(&self, event_idx: u32) -> bool {
        event_idx >= self.event_start_idx && event_idx <= self.event_end_idx
    }

    #[inline]
    pub fn get_counter_mask(&self) -> u32 {
        self.counters_mask
    }

    #[inline]
    pub fn is_overlap(&self, other_map: &EventToCounterMap) -> bool {
        if (self.event_end_idx < other_map.event_start_idx
            && self.event_end_idx < other_map.event_end_idx)
            || (self.event_start_idx > other_map.event_start_idx
                && self.event_start_idx > other_map.event_end_idx)
        {
            return false;
        }
        true
    }
}

#[derive(Debug)]
pub struct RawEventToCounterMap {
    counters_mask: u32,    // Bitmask of supported counters
    raw_event_select: u64, // Value to program into mhpmeventX
    select_mask: u64,      // Mask for selecting bits (optional use)
}

impl RawEventToCounterMap {
    pub fn new(counters_mask: u32, raw_event_select: u64, select_mask: u64) -> Self {
        Self {
            counters_mask,
            raw_event_select,
            select_mask,
        }
    }

    #[inline]
    pub const fn have_event(&self, event_idx: u64) -> bool {
        self.raw_event_select == (event_idx & self.select_mask)
    }

    #[inline]
    pub const fn get_counter_mask(&self) -> u32 {
        self.counters_mask
    }

    #[inline]
    pub const fn is_overlap(&self, other_map: &RawEventToCounterMap) -> bool {
        self.select_mask == other_map.select_mask
            && self.raw_event_select == other_map.raw_event_select
    }
}

pub(super) fn pmu_firmware_counter_increment(code: u16) {
    if super::pmu().is_none() {
        return;
    }
    let mut pmu_state = current_state().lock();
    // Most SBI calls run without firmware event counters enabled.
    if pmu_state.fw_counter_state == 0 {
        return;
    }
    let event = EventIdx::firmware(code).bits();
    for fw_idx in 0..PMU_FIRMWARE_COUNTER_MAX {
        let counter_idx = pmu_state.hw_counters_num + fw_idx;
        if pmu_state.active_event[counter_idx] == event
            && pmu_state.is_firmware_event_start(counter_idx)
        {
            pmu_state.fw_counter[fw_idx] = pmu_state.fw_counter[fw_idx].wrapping_add(1);
        }
    }
}

/// Reads the event mappings of the PMU selected during platform discovery.
pub(crate) fn from_node(pmu: FdtNode<'_, '_>) -> Option<EventMappings> {
    let mut event_mappings = EventMappings::default();

    if let Some(property) = pmu.property("riscv,event-to-mhpmevent") {
        let rows = property_rows::<3>(property.value)?;
        for row in rows {
            let event = row[0];
            let mhpmevent = (u64::from(row[1]) << 32) | u64::from(row[2]);
            event_mappings.insert_event_to_mhpmevent(event, mhpmevent);
            debug!(
                "pmu: insert event: 0x{:08x}, mhpmevent: {:#016x}",
                event, mhpmevent
            );
        }
    }

    if let Some(property) = pmu.property("riscv,event-to-mhpmcounters") {
        let rows = property_rows::<3>(property.value)?;
        for row in rows {
            let event_to_counter = EventToCounterMap::new(row[2], row[0], row[1]);
            debug!("pmu: insert event_to_mhpmcounter: {:x?}", event_to_counter);
            event_mappings.insert_event_to_mhpmcounter(event_to_counter);
        }
    }

    if let Some(property) = pmu.property("riscv,raw-event-to-mhpmcounters") {
        let rows = property_rows::<5>(property.value)?;
        for row in rows {
            let raw_event_select = (u64::from(row[0]) << 32) | u64::from(row[1]);
            let select_mask = (u64::from(row[2]) << 32) | u64::from(row[3]);
            let counters_mask = row[4];
            let raw_event_to_counter =
                RawEventToCounterMap::new(counters_mask, raw_event_select, select_mask);
            debug!(
                "pmu: insert raw_event_to_mhpmcounter: {:x?}",
                raw_event_to_counter
            );
            event_mappings.insert_raw_event_to_mhpmcounter(raw_event_to_counter);
        }
    }
    Some(event_mappings)
}
