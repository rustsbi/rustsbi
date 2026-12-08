//! SBI Performance Monitoring Unit (PMU) extension.

mod firmware;
mod hardware;

pub(super) use firmware::FirmwareEvent;
pub(crate) use hardware::EventMap;

use firmware::{FIRMWARE_COUNTER_COUNT, FirmwarePmu};
use hardware::{HardwareEvent, HardwarePmu};
use runtime::{
    Result,
    boot::DeviceTreeView,
    hart::{
        HartId, Xlen,
        pmu::{CounterId, PerformanceMonitor},
    },
    rustsbi::{self, SbiRet},
    trap::{self, TrapException},
};
use sbi_spec::pmu::{
    CounterInfo, EventIdx, cache_event, cache_operation, event_type, flags, hardware_event,
};

use crate::devicetree::{find_first, is_compatible};

/// Records one occurrence of a standard SBI firmware event on the current hart.
#[inline]
pub(super) fn record(event: FirmwareEvent) {
    if let Some(fw) = FirmwarePmu::get() {
        fw.record_current(event);
    }
}

/// Resets the current hart's PMU state before a non-retentive resume.
pub(super) fn reset_current() {
    PerformanceMonitor::current().stop_programmable();
    let Ok(hart) = HartId::current() else {
        return;
    };
    if let Some(hw) = HardwarePmu::get() {
        hw.reset_hart(hart);
    }
    if let Some(fw) = FirmwarePmu::get() {
        fw.reset_hart(hart);
    }
}

/// Parses optional hardware PMU event mappings from `fdt`.
pub(crate) fn describe_event_map(fdt: &DeviceTreeView<'_>) -> Result<EventMap> {
    let pmu_node = find_first(fdt, |node| {
        Ok(is_compatible(node, &["riscv,pmu"]).then_some(node))
    })?;
    Ok(pmu_node.and_then(EventMap::from_node).unwrap_or_default())
}

/// Initializes per-hart PMU services and registers the Runtime trap exception observer.
pub(crate) fn init(event_map: EventMap) -> Result<SbiPmu> {
    let hardware = HardwarePmu::init(event_map)?;
    let firmware = FirmwarePmu::init()?;
    trap::set_exception_observer(record_trap_exception)?;
    Ok(SbiPmu { hardware, firmware })
}

fn record_trap_exception(exception: TrapException) {
    let event = match exception {
        TrapException::IllegalInstruction => FirmwareEvent::IllegalInsn,
        TrapException::LoadMisaligned => FirmwareEvent::MisalignedLoad,
        TrapException::StoreMisaligned => FirmwareEvent::MisalignedStore,
        TrapException::LoadAccess => FirmwareEvent::AccessLoad,
        TrapException::StoreAccess => FirmwareEvent::AccessStore,
        _ => return,
    };
    record(event);
}

/// SBI PMU extension combining hardware counters and per-hart firmware event counters.
pub(crate) struct SbiPmu {
    hardware: &'static HardwarePmu,
    firmware: &'static FirmwarePmu,
}

impl SbiPmu {
    fn read_fw_counter(&self, counter_idx: usize) -> Result<(HartId, u64), SbiRet> {
        let hart = HartId::current().map_err(|_| SbiRet::failed())?;
        let hw_pmu = PerformanceMonitor::current();
        let fw_slot = counter_idx
            .checked_sub(fw_counter_base(&hw_pmu))
            .filter(|&slot| slot < FIRMWARE_COUNTER_COUNT)
            .ok_or_else(SbiRet::invalid_param)?;
        Ok((hart, self.firmware.read(hart, fw_slot)))
    }
}

#[inline]
fn fw_counter_base(hw_pmu: &PerformanceMonitor) -> usize {
    hw_pmu
        .counters()
        .next_back()
        .map_or(0, |counter| usize::from(counter.id().index()) + 1)
}

struct CounterSelection {
    hart: HartId,
    hw_pmu: PerformanceMonitor,
    fw_base: usize,
    base: usize,
    bits: usize,
}

impl CounterSelection {
    fn validate(base: usize, bits: usize) -> Result<Self, SbiRet> {
        let hart = HartId::current().map_err(|_| SbiRet::failed())?;
        let hw_pmu = PerformanceMonitor::current();
        let fw_base = fw_counter_base(&hw_pmu);
        let highest = bits
            .checked_ilog2()
            .and_then(|msb| base.checked_add(msb as usize))
            .ok_or_else(SbiRet::invalid_param)?;
        if highest >= fw_base + FIRMWARE_COUNTER_COUNT {
            return Err(SbiRet::invalid_param());
        }
        let selection = Self {
            hart,
            hw_pmu,
            fw_base,
            base,
            bits,
        };
        let valid = selection.indices().all(|index| {
            index >= fw_base
                || CounterId::new(index as u16)
                    .and_then(|id| selection.hw_pmu.counter(id))
                    .is_some()
        });
        if !valid {
            return Err(SbiRet::invalid_param());
        }
        Ok(selection)
    }

    fn indices(&self) -> impl Iterator<Item = usize> + Clone + use<> {
        let base = self.base;
        let mut bits = self.bits;
        core::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let index = base + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            Some(index)
        })
    }

    fn hw_indices(&self) -> impl Iterator<Item = usize> + use<> {
        let fw_base = self.fw_base;
        self.indices().take_while(move |&index| index < fw_base)
    }

    fn fw_slots(&self) -> impl Iterator<Item = usize> + use<> {
        let fw_base = self.fw_base;
        self.indices()
            .skip_while(move |&index| index < fw_base)
            .map(move |index| index - fw_base)
    }
}

enum PmuEvent {
    Hardware(HardwareEvent),
    Firmware(FirmwareEvent),
}

impl PmuEvent {
    fn decode(event_idx: usize, event_data: u64) -> Result<Self, SbiRet> {
        let idx = EventIdx::from_bits(event_idx);
        if idx.bits() >> 20 != 0 {
            return Err(SbiRet::invalid_param());
        }
        let code = idx.event_code();
        match idx.event_type() {
            event_type::HARDWARE_GENERAL
                if (hardware_event::CPU_CYCLES..=hardware_event::REF_CPU_CYCLES)
                    .contains(&usize::from(code)) =>
            {
                Ok(Self::Hardware(HardwareEvent {
                    idx,
                    data: event_data,
                }))
            }
            event_type::HARDWARE_CACHE
                if idx.cache_id() <= cache_event::NODE
                    && idx.cache_op_id() <= cache_operation::PREFETCH =>
            {
                Ok(Self::Hardware(HardwareEvent {
                    idx,
                    data: event_data,
                }))
            }
            event_type::HARDWARE_RAW | event_type::HARDWARE_RAW_V2 if code == 0 => {
                Ok(Self::Hardware(HardwareEvent {
                    idx,
                    data: event_data,
                }))
            }
            event_type::FIRMWARE if code >= 256 => Err(SbiRet::not_supported()),
            event_type::FIRMWARE => FirmwareEvent::from_code(code)
                .map(Self::Firmware)
                .ok_or_else(SbiRet::invalid_param),
            _ => Err(SbiRet::invalid_param()),
        }
    }
}

impl rustsbi::Pmu for SbiPmu {
    #[inline]
    fn num_counters(&self) -> usize {
        fw_counter_base(&PerformanceMonitor::current()) + FIRMWARE_COUNTER_COUNT
    }

    #[inline]
    fn counter_get_info(&self, counter_idx: usize) -> SbiRet {
        let Ok(hart) = HartId::current() else {
            return SbiRet::failed();
        };
        let hw_pmu = PerformanceMonitor::current();
        let fw_base = fw_counter_base(&hw_pmu);
        let info = if counter_idx < fw_base {
            let Some(counter) =
                CounterId::new(counter_idx as u16).and_then(|id| hw_pmu.counter(id))
            else {
                return SbiRet::invalid_param();
            };
            CounterInfo::hardware(counter.id().user_csr(), counter.width())
        } else if counter_idx - fw_base < FIRMWARE_COUNTER_COUNT {
            CounterInfo::firmware()
        } else {
            return SbiRet::invalid_param();
        };
        match crate::sbi::features::supervisor_xlen(hart) {
            Some(Xlen::X32) => SbiRet::success(info.bits32() as usize),
            Some(Xlen::X64) => SbiRet::success(info.bits()),
            None => SbiRet::failed(),
        }
    }

    #[inline]
    fn counter_config_matching(
        &self,
        counter_idx_base: usize,
        counter_idx_mask: usize,
        config_flags: usize,
        event_idx: usize,
        event_data: u64,
    ) -> SbiRet {
        let Some(flags) = flags::ConfigFlags::from_bits(config_flags) else {
            return SbiRet::invalid_param();
        };
        let selection = match CounterSelection::validate(counter_idx_base, counter_idx_mask) {
            Ok(selection) => selection,
            Err(error) => return error,
        };
        let event = match PmuEvent::decode(event_idx, event_data) {
            Ok(event) => event,
            Err(error) => return error,
        };

        let configured = match event {
            PmuEvent::Firmware(event) => self.firmware.configure(
                selection.hart,
                selection.fw_base,
                selection.indices(),
                event,
                flags,
            ),
            PmuEvent::Hardware(event) => self.hardware.configure(
                selection.hart,
                &selection.hw_pmu,
                selection.indices(),
                event,
                flags,
            ),
        };
        configured.map_or_else(|error| error, SbiRet::success)
    }

    #[inline]
    fn counter_start(
        &self,
        counter_idx_base: usize,
        counter_idx_mask: usize,
        start_flags: usize,
        initial_value: u64,
    ) -> SbiRet {
        let Some(flags) = flags::StartFlags::from_bits(start_flags) else {
            return SbiRet::invalid_param();
        };
        let selection = match CounterSelection::validate(counter_idx_base, counter_idx_mask) {
            Ok(selection) => selection,
            Err(error) => return error,
        };
        if flags.contains(flags::StartFlags::INIT_SNAPSHOT) {
            return SbiRet::no_shmem();
        }
        let initial_value = flags
            .contains(flags::StartFlags::INIT_VALUE)
            .then_some(initial_value);

        if let Err(error) = self.hardware.start_range(
            selection.hart,
            &selection.hw_pmu,
            selection.hw_indices(),
            initial_value,
        ) {
            return error;
        }
        if let Err(error) =
            self.firmware
                .start_range(selection.hart, selection.fw_slots(), initial_value)
        {
            return error;
        }
        SbiRet::success(0)
    }

    #[inline]
    fn counter_stop(
        &self,
        counter_idx_base: usize,
        counter_idx_mask: usize,
        stop_flags: usize,
    ) -> SbiRet {
        let Some(flags) = flags::StopFlags::from_bits(stop_flags) else {
            return SbiRet::invalid_param();
        };
        let selection = match CounterSelection::validate(counter_idx_base, counter_idx_mask) {
            Ok(selection) => selection,
            Err(error) => return error,
        };
        if flags.contains(flags::StopFlags::TAKE_SNAPSHOT) {
            return SbiRet::no_shmem();
        }
        let reset = flags.contains(flags::StopFlags::RESET);

        let hw_already_stopped = match self.hardware.stop_range(
            selection.hart,
            &selection.hw_pmu,
            selection.hw_indices(),
            reset,
        ) {
            Ok(already_stopped) => already_stopped,
            Err(error) => return error,
        };
        let fw_already_stopped =
            match self
                .firmware
                .stop_range(selection.hart, selection.fw_slots(), reset)
            {
                Ok(already_stopped) => already_stopped,
                Err(error) => return error,
            };
        if hw_already_stopped || fw_already_stopped {
            SbiRet::already_stopped()
        } else {
            SbiRet::success(0)
        }
    }

    #[inline]
    fn counter_fw_read(&self, counter_idx: usize) -> SbiRet {
        match self.read_fw_counter(counter_idx) {
            Ok((_, value)) => SbiRet::success(value as usize),
            Err(error) => error,
        }
    }

    #[inline]
    fn counter_fw_read_hi(&self, counter_idx: usize) -> SbiRet {
        let (hart, value) = match self.read_fw_counter(counter_idx) {
            Ok(result) => result,
            Err(error) => return error,
        };
        match hart.supervisor_xlen() {
            Some(Xlen::X32) => SbiRet::success((value >> 32) as usize),
            Some(Xlen::X64) => SbiRet::success(0),
            None => SbiRet::failed(),
        }
    }
}
