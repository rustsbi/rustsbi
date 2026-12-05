//! SBI SSE event registration, scheduling, and lifecycle.

use alloc::vec::Vec;
use sbi_spec::sse::{attr_id, event_id};
use spin::{Mutex, Once};

use runtime::{
    Error, Result,
    hart::{self, HartId},
    ipi::Ipi,
    sse::{self, EventCallbacks, EventContext, Interrupted},
};

use crate::sbi::pmu::{self, PmuHandler};

/// Number of defined event attributes.
pub(super) const ATTR_COUNT: usize = attr_id::INTERRUPTED_A7 as usize + 1;
const INJECTABLE: usize = 1 << 3;
const PENDING: usize = 1 << 2;
const ONE_SHOT: usize = 1;

static SERVICE: Once<EventService> = Once::new();

pub(in crate::sbi) fn has_running() -> bool {
    SERVICE.get().is_some_and(|service| {
        service.with_state(|events, context| {
            events
                .highest(context.hart(), |event| event.state == State::Running)
                .is_some()
        })
    })
}

/// Manages supervisor events and their delivery to the target hart.
pub(super) struct EventService {
    state: Mutex<Events>,
    ipi: &'static Ipi,
    pmu_available: bool,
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
            // Bit 14 identifies platform-specific events in each 16-bit group.
            id if id & (1 << 14) != 0 => Err(Error::NotSupported),
            event_id::LOCAL_HIGH_PRIORITY_RAS
            | event_id::GLOBAL_HIGH_PRIORITY_RAS
            | event_id::LOCAL_LOW_PRIORITY_RAS
            | event_id::GLOBAL_LOW_PRIORITY_RAS => Err(Error::NotSupported),
            _ => Err(Error::InvalidArgs),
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
            target.as_usize(),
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
    harts: Vec<HartEvents>,
    global: Event,
    preferred: HartId,
    /// Recipient of a pending event or the hart running its handler.
    global_hart: Option<HartId>,
}

impl Events {
    fn event(&mut self, kind: Kind, hart: HartId) -> &mut Event {
        match kind {
            Kind::Local => &mut self.harts[hart.index()].local,
            Kind::Global => &mut self.global,
            Kind::DoubleTrap => &mut self.harts[hart.index()].double_trap,
            Kind::PmuOverflow => &mut self.harts[hart.index()].pmu_overflow,
        }
    }

    fn preferred_hart(&self, kind: Kind, hart: HartId) -> HartId {
        match kind {
            Kind::Global => self.preferred,
            _ => hart,
        }
    }

    fn highest(
        &mut self,
        hart: HartId,
        ready: impl Fn(&Event) -> bool,
    ) -> Option<(u32, u32, Kind)> {
        [
            Kind::Local,
            Kind::Global,
            Kind::DoubleTrap,
            Kind::PmuOverflow,
        ]
        .into_iter()
        .filter_map(|kind| {
            if matches!(kind, Kind::Global) && self.global_hart != Some(hart) {
                return None;
            }
            let event = self.event(kind, hart);
            ready(event).then_some((event.priority, kind.id(), kind))
        })
        .min_by_key(|&(priority, id, _)| (priority, id))
    }

    fn runnable(&mut self, hart: HartId) -> Option<Kind> {
        if !self.harts[hart.index()].unmasked {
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

    /// Reassigns an undelivered global event and returns any new recipient.
    fn route_global(&mut self, caller: HartId) -> Option<HartId> {
        if self.global.state == State::Running {
            return None;
        }
        let target = if self.global.state == State::Enabled && self.global.pending {
            self.global_hart
                .into_iter()
                .chain([self.preferred, caller])
                .chain(HartId::all())
                .find(|&hart| self.harts[hart.index()].unmasked && hart::can_receive_ipi(hart))
        } else {
            None
        };
        self.set_global_hart(target)
    }
}

impl EventService {
    /// Installs SSE once, after Runtime has published the hart topology and IPI device.
    /// `pmu_available` permits the standard overflow event on Sscofpmf harts.
    pub(super) fn install(ipi: &'static Ipi, pmu_available: bool) -> Result<&'static Self> {
        let preferred = HartId::current()?;
        let service = SERVICE.call_once(|| Self {
            state: Mutex::new(Events {
                harts: HartId::all().map(|_| HartEvents::default()).collect(),
                global: Event::default(),
                preferred,
                global_hart: None,
            }),
            ipi,
            pmu_available,
        });
        sse::install(service)?;
        Ok(service)
    }

    fn with_state<T>(&self, f: impl FnOnce(&mut Events, &EventContext<'_>) -> T) -> T {
        sse::with_local(|context| f(&mut self.state.lock(), context))
    }

    fn operation<T>(
        &self,
        id: u32,
        f: impl FnOnce(&mut Events, Kind, &EventContext<'_>) -> Result<T>,
    ) -> Result<T> {
        let kind = Kind::from_id(id)?;
        self.with_state(|events, context| {
            self.check_support(kind, context.hart())?;
            f(events, kind, context)
        })
    }

    fn check_support(&self, kind: Kind, hart: HartId) -> Result<()> {
        let supported = match kind {
            Kind::DoubleTrap => sse::supports_double_trap(hart),
            Kind::PmuOverflow => self.pmu_available && pmu::supports_sse_overflow(hart),
            _ => true,
        };
        supported.then_some(()).ok_or(Error::NotSupported)
    }

    // A failed wakeup leaves the event pending for a subsequent trap or injection.
    fn reroute_global(&self, events: &mut Events, context: &EventContext<'_>) -> Result<()> {
        events
            .route_global(context.hart())
            .map_or(Ok(()), |target| context.signal(self.ipi, target))
    }

    /// Takes a snapshot of all attributes in attribute ID order.
    pub(super) fn read_attrs(&self, id: u32) -> Result<[usize; ATTR_COUNT]> {
        self.operation(id, |events, kind, context| {
            let hart = context.hart();
            let target = events.preferred_hart(kind, hart);
            Ok(events.event(kind, hart).attrs(target))
        })
    }

    /// Updates consecutive attributes atomically after validating every value.
    pub(super) fn write_attrs(&self, id: u32, base: usize, values: &[usize]) -> Result<()> {
        self.operation(id, |events, kind, context| {
            let hart = context.hart();
            let end = base
                .checked_add(values.len())
                .filter(|&end| end <= ATTR_COUNT && !values.is_empty())
                .ok_or(Error::InvalidArgs)?;
            let mut preferred = events.preferred_hart(kind, hart);
            let mut event = *events.event(kind, hart);
            for (index, &value) in (base..end).zip(values) {
                match index as u32 {
                    attr_id::PRIORITY | attr_id::CONFIG | attr_id::PREFERRED_HART => {
                        if index as u32 == attr_id::PREFERRED_HART && !matches!(kind, Kind::Global)
                        {
                            return Err(Error::AccessDenied);
                        }
                        if !matches!(event.state, State::Unused | State::Registered) {
                            return Err(Error::InvalidState);
                        }
                        match index as u32 {
                            attr_id::PRIORITY => {
                                event.priority =
                                    u32::try_from(value).map_err(|_| Error::InvalidArgs)?
                            }
                            attr_id::CONFIG if value & !ONE_SHOT == 0 => {
                                event.one_shot = value != 0
                            }
                            attr_id::CONFIG => return Err(Error::InvalidArgs),
                            _ => preferred = HartId::from_raw(value)?,
                        }
                    }
                    attr_id::INTERRUPTED_SEPC..=attr_id::INTERRUPTED_A7 => {
                        if event.state != State::Running {
                            return Err(Error::InvalidState);
                        }
                        if matches!(kind, Kind::Global) && events.global_hart != Some(hart) {
                            return Err(Error::InvalidArgs);
                        }
                        match index as u32 {
                            attr_id::INTERRUPTED_SEPC => event.interrupted.sepc = value,
                            attr_id::INTERRUPTED_FLAGS if value & !0x3f == 0 => {
                                event.interrupted.flags = value
                            }
                            attr_id::INTERRUPTED_FLAGS => return Err(Error::InvalidArgs),
                            attr_id::INTERRUPTED_A6 => event.interrupted.a6 = value,
                            _ => event.interrupted.a7 = value,
                        }
                    }
                    _ => return Err(Error::AccessDenied),
                }
            }
            *events.event(kind, hart) = event;
            if matches!(kind, Kind::Global) {
                events.preferred = preferred;
            }
            Ok(())
        })
    }

    /// Registers a supervisor handler for the event.
    pub(super) fn register(&self, id: u32, pc: usize, arg: usize) -> Result<()> {
        self.operation(id, |events, kind, context| {
            let hart = context.hart();
            if pc & 1 != 0 {
                return Err(Error::InvalidArgs);
            }
            let event = events.event(kind, hart);
            if event.state != State::Unused {
                return Err(Error::InvalidState);
            }
            event.entry_pc = pc;
            event.entry_arg = arg;
            event.state = State::Registered;
            if matches!(kind, Kind::PmuOverflow) {
                pmu::set_overflow_handler(context, PmuHandler::Sse);
            }
            Ok(())
        })
    }

    /// Removes the handler of a registered event.
    pub(super) fn unregister(&self, id: u32) -> Result<()> {
        self.operation(id, |events, kind, context| {
            let hart = context.hart();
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
                pmu::set_overflow_handler(context, PmuHandler::SupervisorTrap);
            }
            Ok(())
        })
    }

    /// Enables delivery of a registered event.
    pub(super) fn enable(&self, id: u32) -> Result<()> {
        self.operation(id, |events, kind, context| {
            let hart = context.hart();
            let event = events.event(kind, hart);
            if event.state != State::Registered {
                return Err(Error::InvalidState);
            }
            event.state = State::Enabled;
            if matches!(kind, Kind::Global) {
                if let Err(error) = self.reroute_global(events, context) {
                    events.global.state = State::Registered;
                    events.set_global_hart(None);
                    return Err(error);
                }
            } else {
                events.publish_ready(hart);
            }
            if matches!(kind, Kind::PmuOverflow) {
                context.enable_pmu();
            }
            Ok(())
        })
    }

    /// Disables delivery of an enabled event.
    pub(super) fn disable(&self, id: u32) -> Result<()> {
        self.operation(id, |events, kind, context| {
            let event = events.event(kind, context.hart());
            if event.state != State::Enabled {
                return Err(Error::InvalidState);
            }
            event.state = State::Registered;
            if matches!(kind, Kind::Global) {
                events.set_global_hart(None);
            } else {
                events.publish_ready(context.hart());
            }
            if matches!(kind, Kind::PmuOverflow) {
                context.disable_pmu();
            }
            Ok(())
        })
    }

    /// Queues an event on its target hart and signals a remote hart if necessary.
    pub(super) fn inject(&self, id: u32, raw_hart: usize) -> Result<()> {
        let kind = Kind::from_id(id)?;
        self.with_state(|events, context| {
            let target = match kind {
                Kind::Global => context.hart(),
                _ => HartId::from_raw(raw_hart)?,
            };
            self.check_support(kind, target)?;
            let previous = events.global_hart;
            let event = events.event(kind, target);
            if !matches!(event.state, State::Enabled | State::Running) {
                return Err(Error::NotReady);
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
                && let Err(error) = context.signal(self.ipi, recipient)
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
        })
    }

    /// Allows events to be delivered on the current hart.
    pub(super) fn hart_unmask(&self) -> Result<()> {
        self.set_unmasked(true)
    }

    /// Stops event delivery on the current hart.
    pub(super) fn hart_mask(&self) -> Result<()> {
        self.set_unmasked(false)
    }

    fn set_unmasked(&self, unmasked: bool) -> Result<()> {
        self.with_state(|events, context| {
            let hart = context.hart();
            if core::mem::replace(&mut events.harts[hart.index()].unmasked, unmasked) == unmasked {
                return Err(if unmasked {
                    Error::AlreadyStarted
                } else {
                    Error::AlreadyStopped
                });
            }
            events.publish_ready(hart);
            let _ = self.reroute_global(events, context);
            Ok(())
        })
    }
}

impl EventCallbacks for EventService {
    fn take_pending(
        &self,
        context: &EventContext<'_>,
        capture: &mut dyn FnMut() -> Interrupted,
    ) -> Option<(usize, usize)> {
        let hart = context.hart();
        let mut events = self.state.lock();
        let kind = events.runnable(hart)?;
        let event = events.event(kind, hart);
        event.interrupted = capture();
        event.pending = false;
        event.state = State::Running;
        let entry = (event.entry_pc, event.entry_arg);
        events.publish_ready(hart);
        Some(entry)
    }

    fn complete_current(&self, context: &EventContext<'_>) -> Option<Interrupted> {
        let hart = context.hart();
        let mut events = self.state.lock();
        let (_, _, kind) = events.highest(hart, |event| event.state == State::Running)?;
        let event = events.event(kind, hart);
        event.finish();
        let interrupted = event.interrupted;
        if matches!(kind, Kind::PmuOverflow) {
            if event.one_shot {
                context.disable_pmu();
            } else {
                context.enable_pmu();
            }
        }
        if matches!(kind, Kind::Global) {
            let _ = self.reroute_global(&mut events, context);
        }
        events.publish_ready(hart);
        Some(interrupted)
    }

    fn pmu_overflow(&self, context: &EventContext<'_>) -> bool {
        let hart = context.hart();
        let mut events = self.state.lock();
        if !pmu::acknowledge_sse_overflow(context) {
            return false;
        }
        let event = &mut events.harts[hart.index()].pmu_overflow;
        if matches!(event.state, State::Enabled | State::Running) {
            event.pending = true;
            events.publish_ready(hart);
        }
        true
    }

    fn queue_double_trap(&self, context: &EventContext<'_>) -> bool {
        let hart = context.hart();
        let mut events = self.state.lock();
        let local = &events.harts[hart.index()];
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
        events.harts[hart.index()].double_trap.pending = true;
        sse::set_ready(hart, true);
        true
    }

    fn hart_stopping(&self, context: &EventContext<'_>) {
        let hart = context.hart();
        let mut events = self.state.lock();
        events.harts[hart.index()] = HartEvents::default();
        if pmu::acknowledge_sse_overflow(context) {
            pmu::set_overflow_handler(context, PmuHandler::SupervisorTrap);
        }
        if events.global_hart == Some(hart) && events.global.state == State::Running {
            events.global.finish();
            events.global.interrupted = Interrupted::default();
        }
        let _ = self.reroute_global(&mut events, context);
        events.publish_ready(hart);
    }
}
