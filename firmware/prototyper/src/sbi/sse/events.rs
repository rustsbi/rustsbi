//! SBI SSE event registration, scheduling, and lifecycle.

use runtime::{
    Error, Result,
    hart::{
        HartId, PerHart,
        pmu::{self, OverflowRoute, PerformanceMonitor},
        supervisor_feature::SupervisorFeature,
    },
    ipi,
    irq::DisabledLocalIrqGuard,
    sse::{self, EventCallbacks, Interrupted},
    sync::{Once, SpinLock, SpinLockGuard},
};
use sbi_spec::sse::{attr_id, event_id};

/// Number of defined event attributes.
pub(super) const ATTR_COUNT: usize = attr_id::INTERRUPTED_A7 as usize + 1;
const INJECTABLE: usize = 1 << 3;
const PENDING: usize = 1 << 2;
const ONE_SHOT: usize = 1;

static SERVICE: Once<EventService> = Once::new();

pub(in crate::sbi) fn has_running() -> bool {
    SERVICE.get().is_some_and(|service| {
        let events = service.state.lock();
        events
            .highest(HartId::current(), |event| event.state == State::Running)
            .is_some()
    })
}

/// Manages supervisor events and their delivery to the target hart.
pub(super) struct EventService {
    state: SpinLock<Events>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum State {
    #[default]
    Unused,
    Registered,
    Enabled,
    Running,
}

#[derive(Clone, Copy)]
enum Kind {
    Local,
    Global,
    DoubleTrap,
    PmuOverflow,
}

impl Kind {
    fn from_id(id: u32) -> Result<Self> {
        match id {
            event_id::SOFTWARE_INJECTED_LOCAL => Ok(Self::Local),
            event_id::SOFTWARE_INJECTED_GLOBAL => Ok(Self::Global),
            event_id::LOCAL_DOUBLE_TRAP => Ok(Self::DoubleTrap),
            event_id::LOCAL_PMU_OVERFLOW => Ok(Self::PmuOverflow),
            id if id & (1 << 14) != 0 => Err(Error::NotSupported),
            event_id::LOCAL_HIGH_PRIORITY_RAS
            | event_id::GLOBAL_HIGH_PRIORITY_RAS
            | event_id::LOCAL_LOW_PRIORITY_RAS
            | event_id::GLOBAL_LOW_PRIORITY_RAS => Err(Error::NotSupported),
            _ => Err(Error::InvalidParam),
        }
    }

    fn id(self) -> u32 {
        match self {
            Self::Local => event_id::SOFTWARE_INJECTED_LOCAL,
            Self::Global => event_id::SOFTWARE_INJECTED_GLOBAL,
            Self::DoubleTrap => event_id::LOCAL_DOUBLE_TRAP,
            Self::PmuOverflow => event_id::LOCAL_PMU_OVERFLOW,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Event {
    state: State,
    pending: bool,
    priority: u32,
    one_shot: bool,
    entry_pc: usize,
    entry_arg: usize,
    interrupted: Interrupted,
}

impl Event {
    fn finish(&mut self) {
        self.state = if self.one_shot {
            State::Registered
        } else {
            State::Enabled
        };
    }

    fn attrs(&self, target: HartId) -> [usize; ATTR_COUNT] {
        [
            INJECTABLE | (usize::from(self.pending) * PENDING) | self.state as usize,
            self.priority as usize,
            usize::from(self.one_shot),
            target.raw(),
            self.entry_pc,
            self.entry_arg,
            self.interrupted.sepc,
            self.interrupted.flags,
            self.interrupted.a6,
            self.interrupted.a7,
        ]
    }
}

#[derive(Default)]
struct HartEvents {
    local: Event,
    double_trap: Event,
    pmu_overflow: Event,
    unmasked: bool,
}

struct Events {
    harts: PerHart<HartEvents>,
    global: Event,
    preferred: HartId,
    global_hart: Option<HartId>,
}

impl Events {
    fn event(&mut self, kind: Kind, hart: HartId) -> &mut Event {
        match kind {
            Kind::Local => &mut self.harts.get_mut(hart).local,
            Kind::Global => &mut self.global,
            Kind::DoubleTrap => &mut self.harts.get_mut(hart).double_trap,
            Kind::PmuOverflow => &mut self.harts.get_mut(hart).pmu_overflow,
        }
    }

    fn preferred_hart(&self, kind: Kind, hart: HartId) -> HartId {
        match kind {
            Kind::Global => self.preferred,
            _ => hart,
        }
    }

    fn highest(&self, hart: HartId, ready: impl Fn(&Event) -> bool) -> Option<(u32, u32, Kind)> {
        let local = self.harts.get(hart);
        let mut best = None;
        let mut consider = |kind: Kind, event: &Event| {
            if ready(event) {
                let key = (event.priority, kind.id());
                if best.is_none_or(|(priority, id, _)| key < (priority, id)) {
                    best = Some((key.0, key.1, kind));
                }
            }
        };
        consider(Kind::Local, &local.local);
        if self.global_hart == Some(hart) {
            consider(Kind::Global, &self.global);
        }
        consider(Kind::DoubleTrap, &local.double_trap);
        consider(Kind::PmuOverflow, &local.pmu_overflow);
        best
    }

    fn runnable(&mut self, hart: HartId) -> Option<Kind> {
        if !self.harts.get(hart).unmasked {
            return None;
        }
        let (_, _, kind) = self.highest(hart, |event| {
            event.state == State::Running || (event.pending && event.state == State::Enabled)
        })?;
        (self.event(kind, hart).state == State::Enabled).then_some(kind)
    }

    fn publish_ready(&mut self, hart: HartId) {
        sse::set_ready(hart, self.runnable(hart).is_some());
    }

    fn set_global_hart(&mut self, target: Option<HartId>) -> Option<HartId> {
        if self.global_hart == target {
            return None;
        }
        let previous = core::mem::replace(&mut self.global_hart, target);
        for hart in previous.into_iter().chain(target) {
            self.publish_ready(hart);
        }
        target
    }

    fn route_global(&mut self, caller: HartId) -> Option<HartId> {
        if self.global.state == State::Running {
            return None;
        }
        let target = if self.global.state == State::Enabled && self.global.pending {
            self.global_hart
                .into_iter()
                .chain([self.preferred, caller])
                .chain(HartId::all())
                .find(|&hart| self.harts.get(hart).unmasked && hart.can_receive_ipi())
        } else {
            None
        };
        self.set_global_hart(target)
    }
}

impl EventService {
    pub(super) fn init() -> Result<&'static Self> {
        let preferred = HartId::current();
        let service = SERVICE.init(Self {
            state: SpinLock::new(Events {
                harts: PerHart::new(|_| HartEvents::default()),
                global: Event::default(),
                preferred,
                global_hart: None,
            }),
        })?;
        sse::install(service)?;
        Ok(service)
    }

    fn check_support(kind: Kind, hart: HartId) -> Result<()> {
        let supported = match kind {
            Kind::DoubleTrap => hart.supports_supervisor_feature(SupervisorFeature::DoubleTrap),
            Kind::PmuOverflow => pmu::supports_machine_overflow(hart),
            _ => true,
        };
        supported.then_some(()).ok_or(Error::NotSupported)
    }

    fn reroute_global(&self, events: &mut Events, caller: HartId) -> Result<()> {
        events.route_global(caller).map_or(Ok(()), ipi::wake_hart)
    }

    fn operation<T>(
        &self,
        id: u32,
        f: impl FnOnce(&mut SpinLockGuard<'_, Events>, Kind, HartId) -> Result<T>,
    ) -> Result<T> {
        let kind = Kind::from_id(id)?;
        let mut guard = self.state.lock();
        let hart = HartId::current();
        Self::check_support(kind, hart)?;
        f(&mut guard, kind, hart)
    }

    pub(super) fn read_attrs(&self, id: u32) -> Result<[usize; ATTR_COUNT]> {
        self.operation(id, |events, kind, hart| {
            let target = events.preferred_hart(kind, hart);
            Ok(events.event(kind, hart).attrs(target))
        })
    }

    pub(super) fn write_attrs(&self, id: u32, base: usize, values: &[usize]) -> Result<()> {
        self.operation(id, |events, kind, hart| {
            let end = base
                .checked_add(values.len())
                .filter(|&end| end <= ATTR_COUNT && !values.is_empty())
                .ok_or(Error::InvalidParam)?;
            let mut preferred = events.preferred_hart(kind, hart);
            let mut event = *events.event(kind, hart);
            for (index, &value) in (base..end).zip(values) {
                match index as u32 {
                    attr_id::PRIORITY | attr_id::CONFIG | attr_id::PREFERRED_HART => {
                        if index as u32 == attr_id::PREFERRED_HART && !matches!(kind, Kind::Global)
                        {
                            return Err(Error::Denied);
                        }
                        if !matches!(event.state, State::Unused | State::Registered) {
                            return Err(Error::InvalidState);
                        }
                        match index as u32 {
                            attr_id::PRIORITY => {
                                event.priority =
                                    u32::try_from(value).map_err(|_| Error::InvalidParam)?
                            }
                            attr_id::CONFIG if value & !ONE_SHOT == 0 => {
                                event.one_shot = value != 0
                            }
                            attr_id::CONFIG => return Err(Error::InvalidParam),
                            _ => preferred = HartId::from_raw(value)?,
                        }
                    }
                    attr_id::INTERRUPTED_SEPC..=attr_id::INTERRUPTED_A7 => {
                        if event.state != State::Running {
                            return Err(Error::InvalidState);
                        }
                        if matches!(kind, Kind::Global) && events.global_hart != Some(hart) {
                            return Err(Error::InvalidParam);
                        }
                        match index as u32 {
                            attr_id::INTERRUPTED_SEPC => event.interrupted.sepc = value,
                            attr_id::INTERRUPTED_FLAGS if value & !0x3f == 0 => {
                                event.interrupted.flags = value
                            }
                            attr_id::INTERRUPTED_FLAGS => return Err(Error::InvalidParam),
                            attr_id::INTERRUPTED_A6 => event.interrupted.a6 = value,
                            _ => event.interrupted.a7 = value,
                        }
                    }
                    _ => return Err(Error::Denied),
                }
            }
            *events.event(kind, hart) = event;
            if matches!(kind, Kind::Global) {
                events.preferred = preferred;
            }
            Ok(())
        })
    }

    pub(super) fn register(&self, id: u32, pc: usize, arg: usize) -> Result<()> {
        self.operation(id, |events, kind, hart| {
            if pc & 1 != 0 {
                return Err(Error::InvalidParam);
            }
            let event = events.event(kind, hart);
            if event.state != State::Unused {
                return Err(Error::InvalidState);
            }
            event.entry_pc = pc;
            event.entry_arg = arg;
            event.state = State::Registered;
            if matches!(kind, Kind::PmuOverflow) {
                PerformanceMonitor::current()
                    .set_overflow_route(OverflowRoute::MachineMasked, events.irq());
            }
            Ok(())
        })
    }

    pub(super) fn unregister(&self, id: u32) -> Result<()> {
        self.operation(id, |events, kind, hart| {
            let event = events.event(kind, hart);
            if event.state != State::Registered {
                return Err(Error::InvalidState);
            }
            event.pending = false;
            event.entry_pc = 0;
            event.entry_arg = 0;
            event.interrupted = Interrupted::default();
            event.state = State::Unused;
            if matches!(kind, Kind::PmuOverflow) {
                PerformanceMonitor::current()
                    .set_overflow_route(OverflowRoute::Supervisor, events.irq());
            }
            Ok(())
        })
    }

    pub(super) fn enable(&self, id: u32) -> Result<()> {
        self.operation(id, |events, kind, hart| {
            let event = events.event(kind, hart);
            if event.state != State::Registered {
                return Err(Error::InvalidState);
            }
            event.state = State::Enabled;
            if matches!(kind, Kind::Global) {
                if let Err(error) = self.reroute_global(events, hart) {
                    events.global.state = State::Registered;
                    events.set_global_hart(None);
                    return Err(error);
                }
            } else {
                events.publish_ready(hart);
            }
            if matches!(kind, Kind::PmuOverflow) {
                PerformanceMonitor::current()
                    .set_overflow_route(OverflowRoute::MachineArmed, events.irq());
            }
            Ok(())
        })
    }

    pub(super) fn disable(&self, id: u32) -> Result<()> {
        self.operation(id, |events, kind, hart| {
            let event = events.event(kind, hart);
            if event.state != State::Enabled {
                return Err(Error::InvalidState);
            }
            event.state = State::Registered;
            if matches!(kind, Kind::Global) {
                events.set_global_hart(None);
            } else {
                events.publish_ready(hart);
            }
            if matches!(kind, Kind::PmuOverflow) {
                PerformanceMonitor::current()
                    .set_overflow_route(OverflowRoute::MachineMasked, events.irq());
            }
            Ok(())
        })
    }

    /// Completes the highest-priority running event on the current hart, returning
    /// its interrupted supervisor context if one was running.
    pub(super) fn complete(&self) -> Option<Interrupted> {
        let hart = HartId::current();
        let mut events = self.state.lock();
        let (_, _, kind) = events.highest(hart, |event| event.state == State::Running)?;
        let event = events.event(kind, hart);
        event.finish();
        let one_shot = event.one_shot;
        let interrupted = event.interrupted;
        if matches!(kind, Kind::PmuOverflow) {
            let route = if one_shot {
                OverflowRoute::MachineMasked
            } else {
                OverflowRoute::MachineArmed
            };
            PerformanceMonitor::current().set_overflow_route(route, events.irq());
        }
        if matches!(kind, Kind::Global) {
            let _ = self.reroute_global(&mut events, hart);
        }
        events.publish_ready(hart);
        Some(interrupted)
    }

    pub(super) fn inject(&self, id: u32, raw_hart: usize) -> Result<()> {
        let kind = Kind::from_id(id)?;
        let mut events = self.state.lock();
        let target = match kind {
            Kind::Global => HartId::current(),
            _ => HartId::from_raw(raw_hart)?,
        };
        Self::check_support(kind, target)?;
        let previous = events.global_hart;
        let event = events.event(kind, target);
        if !matches!(event.state, State::Enabled | State::Running) {
            return Err(Error::InvalidState);
        }
        let was_pending = event.pending;
        event.pending = true;
        let recipient = if matches!(kind, Kind::Global) {
            events.route_global(target);
            events.global_hart
        } else {
            events.publish_ready(target);
            Some(target)
        };
        if let Some(recipient) = recipient
            && let Err(error) = ipi::wake_hart(recipient)
        {
            events.event(kind, target).pending = was_pending;
            if matches!(kind, Kind::Global) {
                events.set_global_hart(previous);
            } else {
                events.publish_ready(target);
            }
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn hart_unmask(&self) -> Result<()> {
        self.set_unmasked(true)
    }

    pub(super) fn hart_mask(&self) -> Result<()> {
        self.set_unmasked(false)
    }

    fn set_unmasked(&self, unmasked: bool) -> Result<()> {
        let hart = HartId::current();
        let mut events = self.state.lock();
        if core::mem::replace(&mut events.harts.get_mut(hart).unmasked, unmasked) == unmasked {
            return Err(if unmasked {
                Error::AlreadyStarted
            } else {
                Error::AlreadyStopped
            });
        }
        events.publish_ready(hart);
        let _ = self.reroute_global(&mut events, hart);
        Ok(())
    }
}

impl EventCallbacks for EventService {
    fn take_pending(
        &self,
        _irq: &DisabledLocalIrqGuard,
        capture: &mut dyn FnMut() -> Interrupted,
    ) -> Option<(usize, usize)> {
        let hart = HartId::current();
        let mut events = self.state.lock();
        let kind = events.runnable(hart)?;
        let event = events.event(kind, hart);
        event.interrupted = capture();
        event.pending = false;
        event.state = State::Running;
        let entry = (event.entry_pc, event.entry_arg);
        // The highest-priority candidate is now running. Nothing else can
        // preempt it until the event set changes under this lock.
        sse::set_ready(hart, false);
        Some(entry)
    }

    fn pmu_overflow(&self, irq: &DisabledLocalIrqGuard) -> bool {
        let hart = HartId::current();
        let mut events = self.state.lock();
        if !PerformanceMonitor::current().acknowledge_overflow(irq) {
            return false;
        }
        let event = &mut events.harts.get_mut(hart).pmu_overflow;
        if matches!(event.state, State::Enabled | State::Running) {
            event.pending = true;
            events.publish_ready(hart);
        }
        true
    }

    fn queue_double_trap(&self, _irq: &DisabledLocalIrqGuard) -> bool {
        let hart = HartId::current();
        let mut events = self.state.lock();
        let local = events.harts.get(hart);
        if !local.unmasked || local.double_trap.state != State::Enabled {
            return false;
        }
        let priority = (local.double_trap.priority, Kind::DoubleTrap.id());
        if events
            .highest(hart, |event| event.state == State::Running)
            .is_some_and(|(prio, id, _)| (prio, id) <= priority)
        {
            return false;
        }
        events.harts.get_mut(hart).double_trap.pending = true;
        sse::set_ready(hart, true);
        true
    }

    fn hart_stopping(&self, hart: HartId, irq: &DisabledLocalIrqGuard) {
        let mut events = self.state.lock();
        *events.harts.get_mut(hart) = HartEvents::default();
        let pmu = PerformanceMonitor::current();
        if pmu.acknowledge_overflow(irq) {
            pmu.set_overflow_route(OverflowRoute::Supervisor, irq);
        }
        if events.global_hart == Some(hart) && events.global.state == State::Running {
            events.global.finish();
            events.global.interrupted = Interrupted::default();
        }
        let _ = self.reroute_global(&mut events, hart);
        events.publish_ready(hart);
    }
}
