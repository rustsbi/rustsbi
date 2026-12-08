//! Machine IMSIC interrupt-file operations under local IRQ exclusion.

use csr::{
    Claim, Read,
    standard::aia::{Eidelivery, Eithreshold, Iid, ImsicRegister, imsic, machine::Mtopei},
};

use crate::{
    Error, Result,
    irq::{self, DisabledLocalIrqGuard},
    sync::Once,
};

/// The interrupt identity reserved for IPIs and the capacity of each machine interrupt file.
pub struct Imsic {
    iid: Iid,
    num_iids: u16,
}

static IMSIC: Once<Imsic> = Once::new();

/// Publishes the machine IMSIC configuration after probing this hart's `mtopei`.
pub fn init(iid: Iid, num_iids: u16) -> Result<()> {
    let mut initialized = false;
    IMSIC.try_call_once(|| -> Result<Imsic> {
        if !(MIN_IID_COUNT..=MAX_IID_COUNT).contains(&num_iids)
            || num_iids % IID_COUNT_GROUP != IID_COUNT_GROUP - 1
            || iid.number() > num_iids
        {
            return Err(Error::InvalidArgs);
        }
        let irq = irq::disable_local();
        Imsic::detect(&irq)?;
        initialized = true;
        Ok(Imsic { iid, num_iids })
    })?;
    initialized.then_some(()).ok_or(Error::AlreadyInitialized)
}

pub(super) fn get() -> Option<&'static Imsic> {
    IMSIC.get()
}

const MIN_IID_COUNT: u16 = 63;
const MAX_IID_COUNT: u16 = Iid::MAX_NUMBER;
const IID_COUNT_GROUP: u16 = 64;
const IID_PER_REGISTER: usize = 32;

impl Imsic {
    fn detect(_irq: &DisabledLocalIrqGuard) -> Result<()> {
        // SAFETY: `.ex_table` handles absent `mtopei` with local IRQs disabled.
        unsafe { Mtopei::try_read() }
            .map(|_| ())
            .map_err(|_| Error::NotSupported)
    }

    pub(super) fn init_hart(&self, irq: &DisabledLocalIrqGuard) -> Result<()> {
        Self::detect(irq)?;
        let selector_stride = usize::BITS as usize / IID_PER_REGISTER;
        let register_count = (usize::from(self.num_iids) + 1).div_ceil(IID_PER_REGISTER);
        let identity = self.iid.number() as usize;
        let word = identity / usize::BITS as usize;

        let bitmaps = (0..register_count)
            .step_by(selector_stride)
            .flat_map(|index| {
                let enable = if index == word * selector_stride {
                    1usize << (identity % usize::BITS as usize)
                } else {
                    0
                };
                [
                    (ImsicRegister::Pending(index as u8), 0),
                    (ImsicRegister::Enable(index as u8), enable),
                ]
            });
        let writes = [
            (ImsicRegister::Delivery, Eidelivery::DISABLED),
            (ImsicRegister::Threshold, Eithreshold::ALL),
        ]
        .into_iter()
        .chain(bitmaps)
        .chain([(ImsicRegister::Delivery, Eidelivery::ENABLED)]);
        // SAFETY: Startup owns the detected interrupt file with local IRQs masked.
        unsafe { imsic::write_machine_registers(writes) }.ok_or(Error::InvalidArgs)
    }

    pub(super) fn claim(&self, _irq: &DisabledLocalIrqGuard) -> bool {
        // SAFETY: This hart's IMSIC is initialized and local IRQs are disabled.
        unsafe { Mtopei::claim() }.iid() == Some(self.iid)
    }
}
