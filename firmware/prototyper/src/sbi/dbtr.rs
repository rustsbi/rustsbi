//! SBI DBTR policy and per-hart trigger state.
//!
//! <https://docs.riscv.org/reference/sbi/v3.0/ext-debug-triggers.html>

#![forbid(unsafe_code)]

use alloc::vec::Vec;
use runtime::{
    Error, Result,
    debug::{self, Control, Trigger},
    hart::{HartId, PerHart, Xlen},
    memory::{PhysAddr, PhysAddrRange, SupervisorMemory},
    rustsbi::{Dbtr, SbiRet},
};
use sbi_spec::binary::{SharedPtr, TriggerMask};
use spin::{Mutex, Once};

const ENTRY_WORDS: usize = 4;
const MAPPED: usize = 1;
const HAVE_HW_TRIGGER: usize = 1 << 5;

struct Slot {
    trigger: Trigger,
    installed: Option<Control>,
}

#[derive(Default)]
struct HartState {
    shmem: Option<PhysAddr>,
    slots: Option<Vec<Slot>>,
}

impl HartState {
    fn slots(&mut self) -> &mut [Slot] {
        self.slots.get_or_insert_with(|| {
            let mut slots = Vec::new();
            debug::visit_triggers(|trigger| {
                slots.push(Slot {
                    trigger,
                    installed: None,
                })
            });
            slots
        })
    }
}

#[derive(Default)]
struct LocalDbtr {
    count: Once<usize>,
    state: Mutex<HartState>,
}

/// SBI debug-trigger service with per-hart registrations and allocations.
pub(crate) struct SbiDbtr {
    harts: PerHart<LocalDbtr>,
    supervisor_memory: &'static SupervisorMemory,
}

impl SbiDbtr {
    pub(crate) fn new(supervisor_memory: &'static SupervisorMemory) -> Result<Self> {
        Ok(Self {
            harts: PerHart::new(|_| LocalDbtr::default())?,
            supervisor_memory,
        })
    }

    fn with_shmem(&self, f: impl FnOnce(&mut [Slot], Shmem) -> Result<(), SbiRet>) -> SbiRet {
        let Ok(hart) = HartId::current() else {
            return SbiRet::failed();
        };
        let mut state = self.harts.get(hart).state.lock();
        let Some(base) = state.shmem else {
            return SbiRet::no_shmem();
        };
        let Some(xlen) = super::features::supervisor_xlen(hart) else {
            return SbiRet::failed();
        };
        let shmem = Shmem {
            base,
            xlen,
            memory: self.supervisor_memory,
        };
        f(state.slots(), shmem).err().unwrap_or(SbiRet::success(0))
    }

    fn modify_mask(
        &self,
        triggers: TriggerMask,
        mut f: impl FnMut(&mut Slot, Control) -> Result<()>,
    ) -> SbiRet {
        let Ok(hart) = HartId::current() else {
            return SbiRet::failed();
        };
        let mut state = self.harts.get(hart).state.lock();
        let slots = state.slots();
        let (mask, base) = triggers.into_inner();
        let selected = (0..usize::BITS as usize)
            .filter(|bit| mask & (1 << bit) != 0)
            .map(|bit| base.saturating_add(bit));
        if selected
            .clone()
            .any(|index| slots.get(index).is_none_or(|slot| slot.installed.is_none()))
        {
            return SbiRet::invalid_param();
        }
        for index in selected {
            let slot = &mut slots[index];
            let control = slot.installed.expect("validated mapped trigger");
            if f(slot, control).is_err() {
                return SbiRet::failed();
            }
        }
        SbiRet::success(0)
    }
}

impl Dbtr for SbiDbtr {
    fn _rustsbi_probe(&self) -> usize {
        usize::from(self.num_triggers(0) != 0)
    }

    fn num_triggers(&self, tdata1: usize) -> usize {
        let Ok(hart) = HartId::current() else {
            return 0;
        };
        let local = self.harts.get(hart);
        if tdata1 == 0 {
            return *local.count.call_once(|| local.state.lock().slots().len());
        }
        let mut state = local.state.lock();
        let slots = state.slots();
        let Some(xlen) = super::features::supervisor_xlen(hart) else {
            return 0;
        };
        let Ok(control) = Control::from_word(tdata1, xlen) else {
            return 0;
        };
        slots
            .iter()
            .filter(|slot| slot.trigger.supports_configuration(control, slot.installed))
            .count()
    }

    fn set_shmem(&self, shmem: SharedPtr<u8>, flags: usize) -> SbiRet {
        let Ok(hart) = HartId::current() else {
            return SbiRet::failed();
        };
        if flags != 0 {
            return SbiRet::invalid_param();
        }
        let mut state = self.harts.get(hart).state.lock();
        let base = PhysAddr::new(shmem.phys_addr_lo());
        let high = shmem.phys_addr_hi();
        if high == usize::MAX && base.as_usize() == usize::MAX {
            state.shmem = None;
            return SbiRet::success(0);
        }

        let Some(xlen) = super::features::supervisor_xlen(hart) else {
            return SbiRet::failed();
        };
        if !base.is_aligned_to(xlen.bytes()) {
            return SbiRet::invalid_param();
        }
        if high != 0 {
            return SbiRet::invalid_address();
        }

        let words = (state.slots().len() * ENTRY_WORDS).max(1);
        let Ok(range) = PhysAddrRange::from_start_len(base, words * xlen.bytes()) else {
            return SbiRet::invalid_address();
        };
        if self.supervisor_memory.check_range(range).is_err() {
            return SbiRet::invalid_address();
        }

        state.shmem = Some(base);
        SbiRet::success(0)
    }

    fn read_triggers(&self, base: usize, count: usize) -> SbiRet {
        self.with_shmem(|slots, shmem| {
            let end = base
                .checked_add(count)
                .filter(|&end| end < slots.len())
                .ok_or_else(SbiRet::bad_range)?;
            for (i, slot) in slots[base..end].iter().enumerate() {
                let words = if let Some(control) = slot.installed {
                    let [tdata1, tdata2, tdata3] = slot
                        .trigger
                        .read(control, shmem.xlen)
                        .map_err(|_| SbiRet::failed())?;
                    let state = MAPPED
                        | (control.modes() << 1)
                        | HAVE_HW_TRIGGER
                        | (slot.trigger.index() << 8);
                    [state, tdata1, tdata2, tdata3]
                } else {
                    [0; ENTRY_WORDS]
                };
                shmem.write(i, &words)?;
            }
            Ok(())
        })
    }

    fn install_triggers(&self, count: usize) -> SbiRet {
        self.with_shmem(|slots, shmem| {
            if count >= slots.len() {
                return Err(SbiRet::bad_range());
            }
            let mut entries = Vec::new();
            entries
                .try_reserve_exact(count)
                .map_err(|_| SbiRet::failed())?;
            for i in 0..count {
                let words = shmem.read(i).map_err(|err| at(err, i))?;
                let entry =
                    Entry::decode(words, shmem.xlen).map_err(|err| at(config_error(err), i))?;
                if entry.control.chained() && i + 1 == count {
                    return Err(at(SbiRet::invalid_param(), i));
                }
                if !slots
                    .iter()
                    .any(|slot| slot.trigger.supports_type(entry.control))
                {
                    return Err(at(SbiRet::not_supported(), i));
                }
                entries.push(entry);
            }

            let mut installed = 0;
            let result = (|| {
                for group in entries.split_inclusive_mut(|entry| !entry.control.chained()) {
                    install_group(slots, group, shmem.xlen)
                        .map_err(|err| at(err, installed + err.value))?;
                    installed += group.len();
                }
                for (i, entry) in entries.iter().enumerate() {
                    shmem.write(i, &[entry.index]).map_err(|err| at(err, i))?;
                }
                Ok(())
            })();
            if result.is_err() {
                for entry in entries[..installed].iter().rev() {
                    let _ = slots[entry.index].clear(entry.control);
                }
            }
            result
        })
    }

    fn update_triggers(&self, count: usize) -> SbiRet {
        self.with_shmem(|slots, shmem| {
            if count >= slots.len() {
                return Err(SbiRet::bad_range());
            }
            for i in 0..count {
                let words = shmem.read(i).map_err(|err| at(err, i))?;
                let slot = slots
                    .get_mut(words[0])
                    .ok_or_else(|| at(SbiRet::invalid_param(), i))?;
                let current = slot.installed.ok_or_else(|| at(SbiRet::failed(), i))?;
                // An installed trigger can only be updated with its original type.
                let entry =
                    Entry::decode(words, shmem.xlen).map_err(|_| at(SbiRet::invalid_param(), i))?;
                if !current.matches(entry.control) {
                    return Err(at(SbiRet::invalid_param(), i));
                }
                slot.program(&entry, shmem.xlen).map_err(|err| at(err, i))?;
            }
            Ok(())
        })
    }

    fn uninstall_triggers(&self, triggers: TriggerMask) -> SbiRet {
        self.modify_mask(triggers, Slot::clear)
    }

    fn enable_triggers(&self, triggers: TriggerMask) -> SbiRet {
        self.modify_mask(triggers, |slot, control| {
            slot.trigger.set_enabled(control, true)
        })
    }

    fn disable_triggers(&self, triggers: TriggerMask) -> SbiRet {
        self.modify_mask(triggers, |slot, control| {
            slot.trigger.set_enabled(control, false)
        })
    }
}

impl Slot {
    fn clear(&mut self, control: Control) -> Result<()> {
        self.trigger.clear(control)?;
        self.installed = None;
        Ok(())
    }

    fn program(&mut self, entry: &Entry, xlen: Xlen) -> Result<(), SbiRet> {
        self.trigger
            .program(
                entry.control,
                entry.tdata2,
                entry.tdata3,
                xlen,
                self.installed,
            )
            .map_err(config_error)?;
        self.installed = Some(entry.control);
        Ok(())
    }
}

fn install_group(slots: &mut [Slot], group: &mut [Entry], xlen: Xlen) -> Result<(), SbiRet> {
    let mut error = SbiRet::failed();
    for base in 0..=slots.len() - group.len() {
        let first = slots[base].trigger.index();
        // A predecessor can remain mapped after uninstalling part of a chain.
        if base > 0 {
            let previous = &slots[base - 1];
            if previous.trigger.index() + 1 == first
                && previous.installed.is_some_and(Control::chained)
            {
                continue;
            }
        }
        let fits = slots[base..]
            .iter()
            .zip(group.iter())
            .enumerate()
            .all(|(i, (slot, entry))| {
                slot.trigger.index() == first + i
                    && slot.installed.is_none()
                    && slot.trigger.supports_type(entry.control)
            });
        if !fits {
            continue;
        }

        let mut installed = 0;
        for (index, entry) in (base..).zip(group.iter_mut()) {
            if let Err(err) = slots[index].program(entry, xlen) {
                error = at(err, installed);
                break;
            }
            entry.index = index;
            installed += 1;
        }
        if installed == group.len() {
            return Ok(());
        }
        for entry in group[..installed].iter().rev() {
            slots[entry.index]
                .clear(entry.control)
                .map_err(|_| at(SbiRet::failed(), installed))?;
        }
        // Tinfo describes types. Different slots can implement different optional bits.
        if error.error != SbiRet::not_supported().error {
            return Err(error);
        }
    }
    Err(error)
}

fn at(ret: SbiRet, i: usize) -> SbiRet {
    SbiRet { value: i, ..ret }
}

fn config_error(error: Error) -> SbiRet {
    match error {
        Error::InvalidArgs => SbiRet::invalid_param(),
        Error::NotSupported => SbiRet::not_supported(),
        _ => SbiRet::failed(),
    }
}

struct Entry {
    index: usize,
    control: Control,
    tdata2: usize,
    tdata3: usize,
}

impl Entry {
    fn decode([index, tdata1, tdata2, tdata3]: [usize; ENTRY_WORDS], xlen: Xlen) -> Result<Self> {
        let control = Control::from_word(tdata1, xlen)?;
        Ok(Self {
            index,
            control,
            tdata2,
            tdata3,
        })
    }
}

struct Shmem {
    base: PhysAddr,
    xlen: Xlen,
    memory: &'static SupervisorMemory,
}

impl Shmem {
    fn addr(&self, index: usize) -> Result<PhysAddr, SbiRet> {
        self.base
            .checked_add(index * ENTRY_WORDS * self.xlen.bytes())
            .ok_or_else(SbiRet::invalid_address)
    }

    fn read(&self, index: usize) -> Result<[usize; ENTRY_WORDS], SbiRet> {
        let width = self.xlen.bytes();
        let mut raw = [0; ENTRY_WORDS * size_of::<usize>()];
        let bytes = &mut raw[..ENTRY_WORDS * width];
        self.memory
            .read(self.addr(index)?, bytes)
            .map_err(|_| SbiRet::invalid_address())?;
        let mut words = [0; ENTRY_WORDS];
        for (word, bytes) in words.iter_mut().zip(bytes.chunks_exact(width)) {
            let mut native = [0; size_of::<usize>()];
            native[..width].copy_from_slice(bytes);
            *word = usize::from_le_bytes(native);
        }
        Ok(words)
    }

    fn write(&self, index: usize, words: &[usize]) -> Result<(), SbiRet> {
        let width = self.xlen.bytes();
        let mut raw = [0; ENTRY_WORDS * size_of::<usize>()];
        let bytes = &mut raw[..words.len() * width];
        for (word, bytes) in words.iter().zip(bytes.chunks_exact_mut(width)) {
            bytes.copy_from_slice(&word.to_le_bytes()[..width]);
        }
        self.memory
            .write(self.addr(index)?, bytes)
            .map_err(|_| SbiRet::invalid_address())
    }
}
