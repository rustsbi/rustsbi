//! SBI Performance Monitoring Unit (PMU) extension.

mod firmware;
mod hardware;

pub(super) use firmware::FirmwareEvent;

use firmware::{FIRMWARE_COUNTER_COUNT, FirmwarePmu};
use hardware::{EventMap, HardwareEvent, HardwarePmu};
use runtime::{
    Result,
    boot::DeviceTreeView,
    hart::{
        HartId, Xlen,
        pmu::{Counter, CounterId, PerformanceMonitor},
    },
    rustsbi::{self, SbiRet},
    sync::Once,
    trap::{self, TrapException},
};
use sbi_spec::binary::SharedPtr;
use sbi_spec::pmu::{
    CounterInfo, EventIdx, EventInfo, cache_event, cache_operation, event_type, flags,
    hardware_event,
};

use super::shmem;
use crate::devicetree::{find_first, is_compatible};

struct PmuService {
    hardware: HardwarePmu,
    firmware: FirmwarePmu,
}

static PMU: Once<PmuService> = Once::new();

/// Records one occurrence of a standard SBI firmware event on the current hart.
#[inline]
pub(super) fn record(event: FirmwareEvent) {
    record_many(event, 1);
}

/// Records multiple occurrences with a single access to the hart's counters.
#[inline]
pub(super) fn record_many(event: FirmwareEvent, count: u64) {
    if let Some(pmu) = PMU.get() {
        pmu.firmware.record(event, count);
    }
}

/// Resets the current hart's PMU state before a non-retentive resume.
pub(super) fn reset_current() {
    PerformanceMonitor::current().stop_programmable();
    if let Some(pmu) = PMU.get() {
        pmu.hardware.reset_current();
        pmu.firmware.reset_current();
    }
}

fn describe_event_map(fdt: &DeviceTreeView<'_>) -> Result<EventMap> {
    let pmu_node = find_first(fdt, |node| {
        Ok(is_compatible(node, &["riscv,pmu"]).then_some(node))
    })?;
    Ok(pmu_node.and_then(EventMap::from_node).unwrap_or_default())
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
pub(super) struct SbiPmu {
    service: &'static PmuService,
}

impl SbiPmu {
    /// Parses optional hardware PMU event mappings, publishes per-hart PMU state,
    /// and registers the Runtime trap exception observer.
    pub(super) fn init(fdt: &DeviceTreeView<'_>) -> Result<Self> {
        let event_map = describe_event_map(fdt)?;
        let service = PMU.init(PmuService {
            hardware: HardwarePmu::new(event_map),
            firmware: FirmwarePmu::new(),
        })?;
        trap::set_exception_observer_without_sbi_calls(record_trap_exception)?;
        Ok(Self { service })
    }

    #[inline]
    fn read_fw_counter(&self, counter_idx: usize) -> Result<u64, SbiRet> {
        let fw_base = PerformanceMonitor::current().counter_index_limit();
        let fw_slot = counter_idx
            .checked_sub(fw_base)
            .filter(|&slot| slot < FIRMWARE_COUNTER_COUNT)
            .ok_or_else(SbiRet::invalid_param)?;
        Ok(self.service.firmware.read(fw_slot))
    }

    /// Reports whether the current hart can program a counter for this event.
    ///
    /// Counter availability and the requested counter selection are dynamic and
    /// stay out of this answer.
    #[inline]
    fn is_event_supported(&self, event_idx: usize, event_data: u64) -> bool {
        match PmuEvent::decode(event_idx, event_data) {
            Ok(PmuEvent::Hardware(event)) => self
                .service
                .hardware
                .is_event_supported(&PerformanceMonitor::current(), event),
            Ok(PmuEvent::Firmware(_)) => true,
            Err(_) => false,
        }
    }
}

struct CounterSelection {
    hw_pmu: PerformanceMonitor,
    fw_base: usize,
    base: usize,
    bits: usize,
}

impl CounterSelection {
    #[inline]
    fn validate(base: usize, bits: usize) -> Result<Self, SbiRet> {
        let hw_pmu = PerformanceMonitor::current();
        let fw_base = hw_pmu.counter_index_limit();
        let highest = bits
            .checked_ilog2()
            .and_then(|msb| base.checked_add(msb as usize))
            .ok_or_else(SbiRet::invalid_param)?;
        if highest >= fw_base + FIRMWARE_COUNTER_COUNT {
            return Err(SbiRet::invalid_param());
        }
        let selection = Self {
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

    #[inline]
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

    #[inline]
    fn hw_counters(&self) -> impl Iterator<Item = Counter> + '_ {
        let fw_base = self.fw_base;
        self.indices()
            .take_while(move |&index| index < fw_base)
            .map(|index| {
                CounterId::new(index as u16)
                    .and_then(|id| self.hw_pmu.counter(id))
                    .expect("validated hardware counter")
            })
    }

    #[inline]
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
        PerformanceMonitor::current().counter_index_limit() + FIRMWARE_COUNTER_COUNT
    }

    #[inline]
    fn counter_get_info(&self, counter_idx: usize) -> SbiRet {
        let hw_pmu = PerformanceMonitor::current();
        let fw_base = hw_pmu.counter_index_limit();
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
        match HartId::current_supervisor_xlen() {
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
            PmuEvent::Firmware(event) => self.service.firmware.configure(
                selection.fw_base,
                selection.indices(),
                event,
                flags,
            ),
            PmuEvent::Hardware(event) => self.service.hardware.configure(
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

        if let Err(error) = self
            .service
            .hardware
            .start_range(selection.hw_counters(), initial_value)
        {
            return error;
        }
        if let Err(error) = self
            .service
            .firmware
            .start_range(selection.fw_slots(), initial_value)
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

        let hw_already_stopped = match self
            .service
            .hardware
            .stop_range(selection.hw_counters(), reset)
        {
            Ok(already_stopped) => already_stopped,
            Err(error) => return error,
        };
        let fw_already_stopped = match self
            .service
            .firmware
            .stop_range(selection.fw_slots(), reset)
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
            Ok(value) => SbiRet::success(value as usize),
            Err(error) => error,
        }
    }

    #[inline]
    fn counter_fw_read_hi(&self, counter_idx: usize) -> SbiRet {
        let value = match self.read_fw_counter(counter_idx) {
            Ok(value) => value,
            Err(error) => return error,
        };
        match HartId::current_supervisor_xlen() {
            Some(Xlen::X32) => SbiRet::success((value >> 32) as usize),
            Some(Xlen::X64) => SbiRet::success(0),
            None => SbiRet::failed(),
        }
    }

    #[inline]
    fn event_get_info(
        &self,
        shmem: SharedPtr<&mut [EventInfo]>,
        num_entries: usize,
        flags: usize,
    ) -> SbiRet {
        // `flags` is reserved for future use and must be zero.
        if flags != 0 || num_entries == 0 {
            return SbiRet::invalid_param();
        }
        let Some(len) = num_entries.checked_mul(EventInfo::SIZE) else {
            return SbiRet::invalid_param();
        };

        // Validates entry alignment, native address width, and supervisor RAM.
        let ram = match shmem::validate_region(shmem, EventInfo::SIZE, len) {
            Ok(ram) => ram,
            Err(error) => return error,
        };

        let mut entry = [0u8; EventInfo::SIZE];
        for index in 0..num_entries {
            let offset = index * EventInfo::SIZE;

            if ram.read_bytes(offset, &mut entry).is_err() {
                return SbiRet::invalid_address();
            }
            let mut info = EventInfo::from_le_bytes(entry);
            let event_idx = info.event_idx as usize;
            // Reserved bits [XLEN:20] of `event_idx` must be zero.
            if event_idx & EventIdx::MBZ_MASK != 0 {
                return SbiRet::invalid_param();
            }

            info.set_output(self.is_event_supported(event_idx, info.event_data));
            if ram
                .write_bytes(
                    offset + EventInfo::OUTPUT_OFFSET,
                    &info.output.to_le_bytes(),
                )
                .is_err()
            {
                return SbiRet::invalid_address();
            }
        }

        SbiRet::success(0)
    }
}
