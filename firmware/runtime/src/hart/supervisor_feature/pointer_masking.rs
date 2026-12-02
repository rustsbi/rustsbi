//! Pointer-masking (`menvcfg.PMM`) width validation and CSR access.

use crate::{Error, Result, irq::DisabledLocalIrqGuard};

cfg_select! {
    target_pointer_width = "64" => {
        use csr::{
            Read, Write,
            standard::isa::{
                privileged::machine::Menvcfg, values::pointer_masking::PointerMasking,
            },
        };

        pub(super) fn validate(value: usize) -> Result<()> {
            PointerMasking::from_pmlen(value)
                .map(|_| ())
                .ok_or(Error::InvalidParam)
        }

        pub(super) fn read(_irq: &DisabledLocalIrqGuard) -> Result<usize> {
            // SAFETY: Local IRQs are excluded and `.ex_table` handles optional CSRs.
            let env = unsafe { Menvcfg::try_read() }.map_err(|_| Error::NotSupported)?;
            env.get(Menvcfg::PMM)
                .map(PointerMasking::pmlen)
                .map_err(|_| Error::NotSupported)
        }

        pub(super) fn write(value: usize, _irq: &DisabledLocalIrqGuard) -> Result<()> {
            let mode = PointerMasking::from_pmlen(value).ok_or(Error::InvalidParam)?;
            // SAFETY: Local IRQs are excluded and `.ex_table` handles optional CSRs.
            let mut config = unsafe { Menvcfg::try_read() }
                .map_err(|_| Error::NotSupported)?
                .into_write();
            config.set(Menvcfg::PMM, mode);
            // SAFETY: Preserves all unrelated `menvcfg` fields with MPRV clear.
            unsafe { Menvcfg::try_write(config) }.map_err(|_| Error::NotSupported)
        }

        pub(super) const fn probe_values() -> &'static [usize] {
            const VALUES: &[usize] = &[
                PointerMasking::Bits7.pmlen(),
                PointerMasking::Bits16.pmlen(),
            ];
            VALUES
        }
    }
    target_pointer_width = "32" => {
        pub(super) fn validate(_value: usize) -> Result<()> {
            Err(Error::NotSupported)
        }

        pub(super) fn read(_irq: &DisabledLocalIrqGuard) -> Result<usize> {
            Err(Error::NotSupported)
        }

        pub(super) fn write(_value: usize, _irq: &DisabledLocalIrqGuard) -> Result<()> {
            Err(Error::NotSupported)
        }

        pub(super) fn probe_values() -> &'static [usize] {
            &[]
        }
    }
}
