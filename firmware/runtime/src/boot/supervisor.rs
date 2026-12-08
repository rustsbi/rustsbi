//! Grants the supervisor access to hardware state on physical startup.

#[cfg(target_pointer_width = "32")]
use csr::standard::isa::privileged::machine::try_read_menvcfg_bit;
use csr::{
    Clear, Read, Set, Write,
    standard::isa::{
        privileged::{
            hypervisor::{Hstateen0, Hstateen1, Hstateen2, Hstateen3},
            machine::{
                Mcounteren, Menvcfg, Mseccfg, Mstateen0, Mstateen1, Mstateen2, Mstateen3, Mvendorid,
            },
            supervisor::{Scounteren, Sstateen0, Sstateen1, Sstateen2, Sstateen3},
        },
        values::{cache_block::CacheBlockInvalidate, counter::CounterSet},
    },
    vendor::thead::{Mxstatus, VENDOR_ID as THEAD_VENDOR_ID},
};

use crate::{
    Error, Result,
    hart::{HartIsa, IsaExtensions, supervisor_feature},
    instruction,
    irq::DisabledLocalIrqGuard,
    trap,
};

/// Applies platform supervisor grants and initializes FWFT on the current hart.
///
/// # Safety
///
/// Run in M-mode on physical startup while owning the hart's supervisor
/// environment and authorizing these grants.
pub(super) unsafe fn apply_current_hart(
    extensions: IsaExtensions,
    irq: &DisabledLocalIrqGuard,
    uses_imsic: bool,
) -> Result<()> {
    if HartIsa::read_current().supervisor_xlen().is_none() {
        return Err(Error::NotSupported);
    }
    // SAFETY: Startup owns these grants under local IRQ exclusion.
    unsafe {
        trap::delegate_supervisor_traps(irq);
        // Standard Sv32 and Svpbmt page tables must not use T-Head MAEE.
        if (cfg!(target_pointer_width = "32") || extensions.contains(IsaExtensions::SVPBMT))
            && Mvendorid::read() == THEAD_VENDOR_ID
            && Mxstatus::try_read().is_ok()
        {
            Mxstatus::write(Clear(Mxstatus::MAEE));
        }
        configure_menvcfg(extensions, irq)?;
        if extensions.contains(IsaExtensions::ZKR) {
            let _ = Mseccfg::try_write(Set(Mseccfg::SSEED));
        }
        init_state_enable(extensions.contains(IsaExtensions::SMAIA) && uses_imsic, irq);
        Mcounteren::write(CounterSet::all());
        Scounteren::write(CounterSet::all());
        supervisor_feature::init_current(extensions, irq)
    }
}

unsafe fn configure_menvcfg(extensions: IsaExtensions, irq: &DisabledLocalIrqGuard) -> Result<()> {
    // SAFETY: `.ex_table` handles optional `menvcfg` / `menvcfgh` CSRs.
    let current = match unsafe { Menvcfg::try_read() } {
        Ok(value) => value,
        Err(_) => {
            #[cfg(target_pointer_width = "32")]
            if unsafe { try_read_menvcfg_bit(Menvcfg::LPE) }.is_ok() {
                return Err(Error::NotSupported);
            }
            return Ok(());
        }
    };

    let has_zicbom = extensions.contains(IsaExtensions::ZICBOM);
    let invalidate = if has_zicbom {
        CacheBlockInvalidate::Invalidate
    } else {
        CacheBlockInvalidate::Disabled
    };
    let enable_pbmt = extensions.contains(IsaExtensions::SVPBMT) && !current.get(Menvcfg::PBMTE);
    let mut config = current.into_write();
    config.set(Menvcfg::CBIE, invalidate);
    config.set(Menvcfg::CBCFE, has_zicbom);
    config.set(Menvcfg::CBZE, extensions.contains(IsaExtensions::ZICBOZ));
    if enable_pbmt {
        config.set(Menvcfg::PBMTE, true);
    }
    // SAFETY: Startup owns `menvcfg` and `.ex_table` handles faults.
    unsafe { Menvcfg::try_write(config) }.map_err(|_| Error::NotSupported)?;
    if enable_pbmt {
        instruction::synchronize_translations(irq);
    }
    Ok(())
}

unsafe fn init_state_enable(allow_aia: bool, _irq: &DisabledLocalIrqGuard) {
    // SAFETY: `.ex_table` handles absent `mstateen0`.
    if unsafe { Mstateen0::try_read() }.is_err() {
        return;
    }

    let mut m0 = Mstateen0::zero();
    m0.set(Mstateen0::CONTEXT, true);
    m0.set(Mstateen0::ENVCFG, true);
    m0.set(Mstateen0::SE0, true);
    m0.set(Mstateen0::IMSIC, allow_aia);
    m0.set(Mstateen0::AIA, allow_aia);
    m0.set(Mstateen0::CSRIND, allow_aia);

    let mut m1 = Mstateen1::zero();
    m1.set(Mstateen1::SE0, true);
    let mut m2 = Mstateen2::zero();
    m2.set(Mstateen2::SE0, true);
    let mut m3 = Mstateen3::zero();
    m3.set(Mstateen3::SE0, true);

    unsafe {
        Mstateen0::write(m0);
        Mstateen1::write(m1);
        Mstateen2::write(m2);
        Mstateen3::write(m3);
        if Sstateen0::try_read().is_ok() {
            Sstateen0::write(0);
            Sstateen1::write(0);
            Sstateen2::write(0);
            Sstateen3::write(0);
        }
        if Hstateen0::try_read().is_ok() {
            Hstateen0::write(Hstateen0::zero());
            Hstateen1::write(Hstateen1::zero());
            Hstateen2::write(Hstateen2::zero());
            Hstateen3::write(Hstateen3::zero());
        }
    }
}
