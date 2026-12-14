//! SBI DBTR policy and per-hart trigger state.
//!
//! <https://docs.riscv.org/reference/sbi/v3.0/ext-debug-triggers.html>

use alloc::vec::Vec;
use runtime::{
    Error, Result,
    hart::{
        HartId, PerHart, PerHartCell, Xlen,
        debug::{self, Trigger, TriggerControl},
    },
    memory::SupervisorRam,
    rustsbi::{Dbtr, SbiRet},
    sync::Once,
};
use sbi_spec::binary::{SharedPtr, TriggerMask};

use super::shmem;

const ENTRY_WORDS: usize = 4;
const MAPPED: usize = 1;
const HAVE_HW_TRIGGER: usize = 1 << 5;

#[derive(Default)]
struct HartState {
    shmem: Option<SupervisorRam>,
    triggers: Option<Vec<Trigger>>,
}

impl HartState {
    fn triggers(&mut self) -> &mut [Trigger] {
        self.triggers.get_or_insert_with(debug::discover_triggers)
    }
}

/// SBI debug-trigger service with per-hart registrations and allocations.
pub(super) struct SbiDbtr {
    counts: PerHart<Once<usize>>,
    harts: PerHartCell<HartState>,
}

impl SbiDbtr {
    pub(super) fn new() -> Self {
        Self {
            counts: PerHart::new(|_| Once::new()),
            harts: PerHartCell::new(|_| HartState::default()),
        }
    }

    fn with_shmem(&self, f: impl FnOnce(&mut [Trigger], Shmem) -> Result<(), SbiRet>) -> SbiRet {
        let hart = HartId::current();
        self.harts.with(|state| {
            let Some(ram) = state.shmem else {
                return SbiRet::no_shmem();
            };
            let Some(xlen) = hart.supervisor_xlen() else {
                return SbiRet::failed();
            };
            let shmem = Shmem { ram, xlen };
            f(state.triggers(), shmem)
                .err()
                .unwrap_or(SbiRet::success(0))
        })
    }

    fn modify_mask(
        &self,
        triggers_mask: TriggerMask,
        mut f: impl FnMut(&mut Trigger) -> Result<()>,
    ) -> SbiRet {
        self.harts.with(|state| {
            let triggers = state.triggers();
            let (mask, base) = triggers_mask.into_inner();
            let mut bits = mask;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let index = base.saturating_add(bit);
                if triggers
                    .get(index)
                    .is_none_or(|trigger| trigger.installed().is_none())
                {
                    return SbiRet::invalid_param();
                }
            }
            let mut bits = mask;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let index = base.saturating_add(bit);
                if f(&mut triggers[index]).is_err() {
                    return SbiRet::failed();
                }
            }
            SbiRet::success(0)
        })
    }
}

impl Dbtr for SbiDbtr {
    fn _rustsbi_probe(&self) -> usize {
        usize::from(self.num_triggers(0) != 0)
    }

    fn num_triggers(&self, tdata1: usize) -> usize {
        let hart = HartId::current();
        if tdata1 == 0 {
            return *self
                .counts
                .get(hart)
                .call_once(|| self.harts.with(|state| state.triggers().len()));
        }
        let Some(xlen) = hart.supervisor_xlen() else {
            return 0;
        };
        let Ok(control) = TriggerControl::from_word(tdata1, xlen) else {
            return 0;
        };
        self.harts.with(|state| {
            state
                .triggers()
                .iter()
                .filter(|trigger| trigger.supports_configuration(control))
                .count()
        })
    }

    fn set_shmem(&self, shared_memory: SharedPtr<u8>, flags: usize) -> SbiRet {
        if flags != 0 {
            return SbiRet::invalid_param();
        }
        let hart = HartId::current();
        self.harts.with(|state| {
            if shmem::is_disable_sentinel(shared_memory) {
                state.shmem = None;
                return SbiRet::success(0);
            }
            let Some(xlen) = hart.supervisor_xlen() else {
                return SbiRet::failed();
            };
            let words = (state.triggers().len() * ENTRY_WORDS).max(1);
            let Some(len) = words.checked_mul(xlen.bytes()) else {
                return SbiRet::invalid_address();
            };
            let ram = match shmem::validate_region(shared_memory, xlen.bytes(), len) {
                Ok(ram) => ram,
                Err(error) => return error,
            };
            state.shmem = Some(ram);
            SbiRet::success(0)
        })
    }

    fn read_triggers(&self, base: usize, count: usize) -> SbiRet {
        self.with_shmem(|triggers, shmem| {
            // SBI v3.0 DBTR defines `SBI_ERR_BAD_RANGE` when `base + count >= trig_max`.
            let end = base
                .checked_add(count)
                .filter(|&end| end < triggers.len())
                .ok_or_else(SbiRet::bad_range)?;
            for (i, trigger) in triggers[base..end].iter().enumerate() {
                let words = if let Some(control) = trigger.installed() {
                    let regs = trigger.read(shmem.xlen).map_err(|_| SbiRet::failed())?;
                    let state =
                        MAPPED | (control.modes() << 1) | HAVE_HW_TRIGGER | (trigger.index() << 8);
                    [state, regs.tdata1, regs.tdata2, regs.tdata3]
                } else {
                    [0; ENTRY_WORDS]
                };
                shmem.write(i, &words)?;
            }
            Ok(())
        })
    }

    fn install_triggers(&self, count: usize) -> SbiRet {
        self.with_shmem(|triggers, shmem| {
            if count >= triggers.len() {
                return Err(SbiRet::bad_range());
            }
            let read_entry = |i| {
                let words = shmem.read(i).map_err(|err| at(err, i))?;
                let entry =
                    Entry::decode(words, shmem.xlen).map_err(|err| at(config_error(err), i))?;
                if entry.control.chained() && i + 1 == count {
                    return Err(at(SbiRet::invalid_param(), i));
                }
                if !triggers
                    .iter()
                    .any(|trigger| trigger.supports_type(entry.control))
                {
                    return Err(at(SbiRet::not_supported(), i));
                }
                Ok(entry)
            };

            // Snapshot single-trigger requests without allocating a vector.
            let mut single;
            let mut batch = Vec::new();
            let entries = if count == 1 {
                single = read_entry(0)?;
                core::slice::from_mut(&mut single)
            } else {
                batch
                    .try_reserve_exact(count)
                    .map_err(|_| SbiRet::failed())?;
                for i in 0..count {
                    batch.push(read_entry(i)?);
                }
                batch.as_mut_slice()
            };

            let mut installed = 0;
            let result = (|| {
                for group in entries.split_inclusive_mut(|entry| !entry.control.chained()) {
                    install_group(triggers, group, shmem.xlen)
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
                    let _ = triggers[entry.index].clear();
                }
            }
            result
        })
    }

    fn update_triggers(&self, count: usize) -> SbiRet {
        self.with_shmem(|triggers, shmem| {
            if count >= triggers.len() {
                return Err(SbiRet::bad_range());
            }
            for i in 0..count {
                let words = shmem.read(i).map_err(|err| at(err, i))?;
                let trigger = triggers
                    .get_mut(words[0])
                    .ok_or_else(|| at(SbiRet::invalid_param(), i))?;
                let current = trigger.installed().ok_or_else(|| at(SbiRet::failed(), i))?;
                let entry =
                    Entry::decode(words, shmem.xlen).map_err(|_| at(SbiRet::invalid_param(), i))?;
                if !current.matches(entry.control) {
                    return Err(at(SbiRet::invalid_param(), i));
                }
                trigger
                    .program(entry.control, entry.tdata2, entry.tdata3, shmem.xlen)
                    .map_err(|err| at(config_error(err), i))?;
            }
            Ok(())
        })
    }

    fn uninstall_triggers(&self, triggers: TriggerMask) -> SbiRet {
        self.modify_mask(triggers, Trigger::clear)
    }

    fn enable_triggers(&self, triggers: TriggerMask) -> SbiRet {
        self.modify_mask(triggers, |trigger| trigger.set_enabled(true))
    }

    fn disable_triggers(&self, triggers: TriggerMask) -> SbiRet {
        self.modify_mask(triggers, |trigger| trigger.set_enabled(false))
    }
}

fn install_group(triggers: &mut [Trigger], group: &mut [Entry], xlen: Xlen) -> Result<(), SbiRet> {
    let mut error = SbiRet::failed();
    for base in 0..=triggers.len() - group.len() {
        let first = triggers[base].index();
        if base > 0 {
            let previous = &triggers[base - 1];
            if previous.index() + 1 == first
                && previous.installed().is_some_and(TriggerControl::chained)
            {
                continue;
            }
        }
        let fits =
            triggers[base..]
                .iter()
                .zip(group.iter())
                .enumerate()
                .all(|(i, (trigger, entry))| {
                    trigger.index() == first + i
                        && trigger.installed().is_none()
                        && trigger.supports_type(entry.control)
                });
        if !fits {
            continue;
        }

        let mut installed = 0;
        for (index, entry) in (base..).zip(group.iter_mut()) {
            if let Err(err) =
                triggers[index].program(entry.control, entry.tdata2, entry.tdata3, xlen)
            {
                error = at(config_error(err), installed);
                break;
            }
            entry.index = index;
            installed += 1;
        }
        if installed == group.len() {
            return Ok(());
        }
        for entry in group[..installed].iter().rev() {
            triggers[entry.index]
                .clear()
                .map_err(|_| at(SbiRet::failed(), installed))?;
        }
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
        Error::InvalidParam => SbiRet::invalid_param(),
        Error::NotSupported => SbiRet::not_supported(),
        _ => SbiRet::failed(),
    }
}

struct Entry {
    index: usize,
    control: TriggerControl,
    tdata2: usize,
    tdata3: usize,
}

impl Entry {
    fn decode([index, tdata1, tdata2, tdata3]: [usize; ENTRY_WORDS], xlen: Xlen) -> Result<Self> {
        let control = TriggerControl::from_word(tdata1, xlen)?;
        Ok(Self {
            index,
            control,
            tdata2,
            tdata3,
        })
    }
}

struct Shmem {
    ram: SupervisorRam,
    xlen: Xlen,
}

impl Shmem {
    fn offset(&self, index: usize) -> Result<usize, SbiRet> {
        index
            .checked_mul(ENTRY_WORDS * self.xlen.bytes())
            .ok_or_else(SbiRet::invalid_address)
    }

    fn read(&self, index: usize) -> Result<[usize; ENTRY_WORDS], SbiRet> {
        let offset = self.offset(index)?;
        match self.xlen {
            Xlen::X32 => {
                let mut raw = [[0; 4]; ENTRY_WORDS];
                self.ram
                    .read_bytes(offset, raw.as_flattened_mut())
                    .map_err(|_| SbiRet::invalid_address())?;
                Ok(raw.map(|bytes| u32::from_le_bytes(bytes) as usize))
            }
            Xlen::X64 => {
                let mut raw = [[0; 8]; ENTRY_WORDS];
                self.ram
                    .read_bytes(offset, raw.as_flattened_mut())
                    .map_err(|_| SbiRet::invalid_address())?;
                Ok(raw.map(|bytes| u64::from_le_bytes(bytes) as usize))
            }
        }
    }

    fn write<const N: usize>(&self, index: usize, words: &[usize; N]) -> Result<(), SbiRet> {
        let offset = self.offset(index)?;
        match self.xlen {
            Xlen::X32 => self.ram.write_bytes(
                offset,
                words.map(|word| (word as u32).to_le_bytes()).as_flattened(),
            ),
            Xlen::X64 => self.ram.write_bytes(
                offset,
                words.map(|word| (word as u64).to_le_bytes()).as_flattened(),
            ),
        }
        .map_err(|_| SbiRet::invalid_address())
    }
}
