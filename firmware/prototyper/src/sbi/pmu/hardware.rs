//! Hardware PMU device-tree event mappings and per-hart counter allocation state.

use alloc::{
    collections::{BTreeMap, btree_map::Entry},
    vec::Vec,
};
use runtime::{
    Result,
    boot::FdtNode,
    hart::{
        PerHartCell,
        pmu::{Counter, CounterId, PerformanceMonitor},
    },
    rustsbi::SbiRet,
};
use sbi_spec::pmu::{EventIdx, event_type, flags::ConfigFlags, hardware_event};

use crate::devicetree::property_rows;

/// First event index in the raw hardware event range.
const RAW_EVENT_BASE: u32 = (event_type::HARDWARE_RAW << 16) as u32;

/// Validated SBI hardware or raw PMU event specification.
#[derive(Clone, Copy)]
pub(super) struct HardwareEvent {
    pub(super) idx: EventIdx,
    pub(super) data: u64,
}

fn fixed_counter_id(idx: EventIdx) -> Option<CounterId> {
    match idx.bits() {
        hardware_event::CPU_CYCLES => Some(CounterId::Cycle),
        hardware_event::INSTRUCTIONS => Some(CounterId::InstructionsRetired),
        _ => None,
    }
}

/// Immutable hardware event-to-counter and selector tables parsed from `/pmu`.
#[derive(Default)]
pub(super) struct EventMap {
    event_to_selector: BTreeMap<u32, u64>,
    event_ranges: Vec<EventRangeEntry>,
    raw_events: Vec<RawEventEntry>,
}

impl EventMap {
    /// Parses event mappings from an enabled `riscv,pmu` device-tree node.
    pub(super) fn from_node(pmu: FdtNode<'_, '_>) -> Option<Self> {
        let mut map = Self::default();
        if let Some(property) = pmu.property("riscv,event-to-mhpmevent") {
            for row in property_rows::<3>(property.value)? {
                let event = row[0];
                let selector = (u64::from(row[1]) << 32) | u64::from(row[2]);
                map.insert_selector(event, selector);
                debug!("pmu: event 0x{event:08x} -> mhpmevent {selector:#016x}");
            }
        }
        if let Some(property) = pmu.property("riscv,event-to-mhpmcounters") {
            for row in property_rows::<3>(property.value)? {
                let entry = EventRangeEntry {
                    counter_mask: row[2],
                    start_event: row[0],
                    end_event: row[1],
                };
                debug!("pmu: event range mapping: {entry:x?}");
                map.insert_event_range(entry);
            }
        }
        if let Some(property) = pmu.property("riscv,raw-event-to-mhpmcounters") {
            for row in property_rows::<5>(property.value)? {
                let entry = RawEventEntry {
                    counter_mask: row[4],
                    select_value: (u64::from(row[0]) << 32) | u64::from(row[1]),
                    select_mask: (u64::from(row[2]) << 32) | u64::from(row[3]),
                };
                debug!("pmu: raw event mapping: {entry:x?}");
                map.insert_raw_event(entry);
            }
        }
        Some(map)
    }

    fn counter_mask(&self, event: HardwareEvent) -> u32 {
        if event.idx.is_raw() {
            self.raw_events
                .iter()
                .find(|entry| entry.matches(event.data))
                .map(|entry| entry.counter_mask)
        } else {
            self.event_ranges
                .iter()
                .find(|entry| entry.matches(event.idx.bits() as u32))
                .map(|entry| entry.counter_mask)
        }
        .unwrap_or(0)
    }

    fn selector(&self, event: HardwareEvent) -> Result<u64, SbiRet> {
        if event.idx.is_raw() {
            let mask = if event.idx.event_type() == event_type::HARDWARE_RAW {
                u64::MAX >> 16
            } else {
                u64::MAX >> 8
            };
            Ok(event.data & mask)
        } else if self.event_to_selector.is_empty() {
            Ok(event.idx.bits() as u64)
        } else {
            self.event_to_selector
                .get(&(event.idx.bits() as u32))
                .copied()
                .ok_or_else(SbiRet::not_supported)
        }
    }

    fn insert_selector(&mut self, event: u32, selector: u64) {
        match self.event_to_selector.entry(event) {
            Entry::Occupied(entry) => error!(
                "Duplicate PMU selector for event 0x{event:08x}: keeping 0x{:016x}, ignoring 0x{selector:016x}",
                entry.get()
            ),
            Entry::Vacant(entry) => {
                entry.insert(selector);
            }
        }
    }

    fn insert_event_range(&mut self, entry: EventRangeEntry) {
        if entry.start_event > entry.end_event || entry.end_event >= RAW_EVENT_BASE {
            error!("Ignoring PMU event-to-mhpmcounters range: {entry:?}");
            return;
        }
        for existing in &self.event_ranges {
            if existing.overlaps(&entry) {
                error!("Overlapping PMU event-to-mhpmcounters entries: {existing:?} and {entry:?}");
                return;
            }
        }
        self.event_ranges.push(entry);
    }

    fn insert_raw_event(&mut self, entry: RawEventEntry) {
        for existing in &self.raw_events {
            if existing.overlaps(&entry) {
                error!(
                    "Overlapping PMU raw-event-to-mhpmcounters entries: {existing:?} and {entry:?}"
                );
                return;
            }
        }
        self.raw_events.push(entry);
    }
}

#[derive(Debug)]
struct EventRangeEntry {
    counter_mask: u32,
    start_event: u32,
    end_event: u32,
}

impl EventRangeEntry {
    const fn matches(&self, event: u32) -> bool {
        event >= self.start_event && event <= self.end_event
    }

    const fn overlaps(&self, other: &Self) -> bool {
        self.start_event <= other.end_event && other.start_event <= self.end_event
    }
}

#[derive(Debug)]
struct RawEventEntry {
    counter_mask: u32,
    select_value: u64,
    select_mask: u64,
}

impl RawEventEntry {
    const fn matches(&self, event_data: u64) -> bool {
        self.select_value == (event_data & self.select_mask)
    }

    const fn overlaps(&self, other: &Self) -> bool {
        self.select_mask == other.select_mask && self.select_value == other.select_value
    }
}

struct HardwareCounters {
    configured_mask: u32,
    failed_config_mask: u32,
}

impl HardwareCounters {
    const fn new() -> Self {
        Self {
            configured_mask: 0,
            failed_config_mask: 0,
        }
    }

    fn configure(
        &mut self,
        hw_pmu: &PerformanceMonitor,
        event_map: &EventMap,
        mut indices: impl Iterator<Item = usize> + Clone,
        event: HardwareEvent,
        flags: ConfigFlags,
    ) -> Result<usize, SbiRet> {
        if flags.contains(ConfigFlags::SKIP_MATCH) {
            let index = indices.next().expect("validated non-empty counter mask");
            let counter = u16::try_from(index)
                .ok()
                .and_then(CounterId::new)
                .and_then(|id| hw_pmu.counter(id))
                .ok_or_else(SbiRet::not_supported)?;
            if !self.is_configured(&counter) {
                return Err(SbiRet::invalid_param());
            }
            self.apply_config_flags(&counter, flags)?;
            return Ok(index);
        }

        let (index, counter) = self.match_free_counter(hw_pmu, event_map, indices, event)?;
        if let Err(error) = self.apply_config_flags(&counter, flags) {
            if matches!(counter.id(), CounterId::Hpm(_)) {
                let _ = self.program_selector(&counter, 0);
            }
            return Err(error);
        }
        if let CounterId::Hpm(hpm) = counter.id() {
            self.configured_mask |= 1u32 << hpm.index();
        }
        Ok(index)
    }

    fn start(&self, counter: &Counter, initial_value: Option<u64>) -> Result<(), SbiRet> {
        if self.failed_config_mask & (1u32 << counter.id().index()) != 0 {
            return Err(SbiRet::failed());
        }
        if counter.is_counting() {
            return Err(SbiRet::already_started());
        }
        counter.clear_overflow_flag().map_err(SbiRet::from)?;
        if let Some(value) = initial_value {
            counter.write_value(value);
        }
        counter.start().map_err(SbiRet::from)
    }

    fn stop(&mut self, counter: &Counter, reset: bool) -> Result<(), SbiRet> {
        let already_stopped = !counter.is_counting();
        if !already_stopped || reset {
            counter.stop().map_err(SbiRet::from)?;
        }
        if reset && let CounterId::Hpm(hpm) = counter.id() {
            self.program_selector(counter, 0).map_err(SbiRet::from)?;
            self.configured_mask &= !(1u32 << hpm.index());
        }
        if already_stopped {
            Err(SbiRet::already_stopped())
        } else {
            Ok(())
        }
    }

    fn is_configured(&self, counter: &Counter) -> bool {
        match counter.id() {
            CounterId::Cycle | CounterId::InstructionsRetired => true,
            CounterId::Hpm(hpm) => self.configured_mask & (1u32 << hpm.index()) != 0,
        }
    }

    fn apply_config_flags(&self, counter: &Counter, flags: ConfigFlags) -> Result<(), SbiRet> {
        let clear = flags.contains(ConfigFlags::CLEAR_VALUE).then_some(0);
        if flags.contains(ConfigFlags::AUTO_START) {
            self.start(counter, clear)
                .map_err(|_| SbiRet::not_supported())?;
        } else if let Some(zero) = clear {
            counter.write_value(zero);
        }
        Ok(())
    }

    fn match_free_counter(
        &mut self,
        hw_pmu: &PerformanceMonitor,
        event_map: &EventMap,
        mut indices: impl Iterator<Item = usize> + Clone,
        event: HardwareEvent,
    ) -> Result<(usize, Counter), SbiRet> {
        let eligible_mask = event_map.counter_mask(event);
        for index in indices.clone() {
            let Some(counter) = u16::try_from(index)
                .ok()
                .and_then(CounterId::new)
                .and_then(|id| hw_pmu.counter(id))
            else {
                continue;
            };
            if eligible_mask & (1u32 << counter.id().index()) == 0
                || self.is_configured(&counter)
                || counter.is_counting()
            {
                continue;
            }
            let selector = event_map.selector(event)?;
            self.program_selector(&counter, selector)
                .map_err(SbiRet::from)?;
            return Ok((index, counter));
        }

        let fixed_id = fixed_counter_id(event.idx).ok_or_else(SbiRet::not_supported)?;
        let fixed_index = usize::from(fixed_id.index());
        let counter = hw_pmu.counter(fixed_id).ok_or_else(SbiRet::not_supported)?;
        let index = indices
            .find(|&idx| idx == fixed_index)
            .filter(|_| !counter.is_counting())
            .ok_or_else(SbiRet::not_supported)?;
        let _ = counter.stop();
        Ok((index, counter))
    }

    fn program_selector(&mut self, counter: &Counter, selector: u64) -> Result<()> {
        let bit = 1u32 << counter.id().index();
        if let Err(error) = counter.set_event(selector) {
            self.failed_config_mask |= bit;
            return Err(error);
        }
        self.failed_config_mask &= !bit;
        Ok(())
    }
}

pub(super) struct HardwarePmu {
    event_map: EventMap,
    per_hart: PerHartCell<HardwareCounters>,
}

impl HardwarePmu {
    pub(super) fn new(event_map: EventMap) -> Self {
        Self {
            event_map,
            per_hart: PerHartCell::new(|_| HardwareCounters::new()),
        }
    }

    pub(super) fn is_event_supported(
        &self,
        hw_pmu: &PerformanceMonitor,
        event: HardwareEvent,
    ) -> bool {
        let counter_mask = self.event_map.counter_mask(event);
        let is_programmable = counter_mask != 0
            && self.event_map.selector(event).is_ok()
            && hw_pmu
                .counters()
                .any(|counter| counter_mask & (1u32 << counter.id().index()) != 0);
        let is_fixed = fixed_counter_id(event.idx).is_some_and(|id| hw_pmu.counter(id).is_some());
        is_programmable || is_fixed
    }

    pub(super) fn configure(
        &self,
        hw_pmu: &PerformanceMonitor,
        indices: impl Iterator<Item = usize> + Clone,
        event: HardwareEvent,
        flags: ConfigFlags,
    ) -> Result<usize, SbiRet> {
        self.per_hart
            .with(|state| state.configure(hw_pmu, &self.event_map, indices, event, flags))
    }

    pub(super) fn start_range(
        &self,
        counters: impl Iterator<Item = Counter>,
        initial_value: Option<u64>,
    ) -> Result<(), SbiRet> {
        let mut counters = counters.peekable();
        if counters.peek().is_none() {
            return Ok(());
        }
        self.per_hart.with(|state| {
            for counter in counters {
                state.start(&counter, initial_value)?;
            }
            Ok(())
        })
    }

    pub(super) fn stop_range(
        &self,
        counters: impl Iterator<Item = Counter>,
        reset: bool,
    ) -> Result<bool, SbiRet> {
        let mut counters = counters.peekable();
        if counters.peek().is_none() {
            return Ok(false);
        }
        self.per_hart.with(|state| {
            let mut any_already_stopped = false;
            for counter in counters {
                match state.stop(&counter, reset) {
                    Ok(()) => {}
                    Err(error) if error == SbiRet::already_stopped() => any_already_stopped = true,
                    Err(error) => return Err(error),
                }
            }
            Ok(any_already_stopped)
        })
    }

    pub(super) fn reset_current(&self) {
        self.per_hart.with(|state| *state = HardwareCounters::new());
    }
}
