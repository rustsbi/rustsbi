//! Access to the device tree received at firmware entry.
//!
//! Memory nodes, reservations, and `status` values follow the Devicetree
//! Specification v0.4, sections 2.3.4, 3.4, and 5.3:
//! <https://github.com/devicetree-org/devicetree-specification/releases/tag/v0.4>.

use crate::{
    Error, Result,
    memory::{PhysAddr, PhysAddrRange},
};

mod boot;
mod view;

pub(crate) use boot::BootDeviceTree;
pub use view::DeviceTreeView;

fn map_fdt_error(error: fdt_patch::Error) -> Error {
    match error {
        fdt_patch::Error::InvalidFdt => Error::InvalidParam,
        fdt_patch::Error::Overflow => Error::InvalidAddress,
        fdt_patch::Error::BufferTooSmall => Error::Failed,
    }
}

fn decode_be_u64(bytes: &[u8]) -> Result<u64> {
    match bytes.len() {
        4 => Ok(u64::from(u32::from_be_bytes(
            bytes.try_into().map_err(|_| Error::InvalidParam)?,
        ))),
        8 => Ok(u64::from_be_bytes(
            bytes.try_into().map_err(|_| Error::InvalidParam)?,
        )),
        _ => Err(Error::InvalidParam),
    }
}

fn decode_be_usize(bytes: &[u8]) -> Result<usize> {
    usize::try_from(decode_be_u64(bytes)?).map_err(|_| Error::InvalidAddress)
}

fn decode_raw_reg_range(address: &[u8], size: &[u8]) -> Result<PhysAddrRange> {
    PhysAddrRange::from_start_len(
        PhysAddr::try_from(decode_be_u64(address)?)?,
        decode_be_usize(size)?,
    )
}
