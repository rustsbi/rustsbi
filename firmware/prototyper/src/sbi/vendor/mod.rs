//! Vendor-specific SBI extensions.

mod allwinner_v821;

use runtime::rustsbi::{SbiRet, VendorSBI};

use crate::board::VendorDevices;

enum VendorKind {
    AllwinnerV821(allwinner_v821::Extensions),
}

/// Board-selected vendor SBI extension dispatch.
pub(super) struct SbiVendor(VendorKind);

impl SbiVendor {
    pub(super) fn new(devices: VendorDevices) -> Self {
        let kind = match devices {
            VendorDevices::AllwinnerV821(devices) => {
                VendorKind::AllwinnerV821(allwinner_v821::Extensions::new(devices))
            }
        };
        Self(kind)
    }
}

impl VendorSBI for SbiVendor {
    #[inline]
    fn probe_extension(&self, extension: usize) -> usize {
        match &self.0 {
            VendorKind::AllwinnerV821(ext) => ext.probe_extension(extension),
        }
    }

    #[inline]
    fn handle_ecall(&self, extension: usize, function: usize, args: [usize; 6]) -> SbiRet {
        match &self.0 {
            VendorKind::AllwinnerV821(ext) => ext.handle_ecall(extension, function, args),
        }
    }
}
