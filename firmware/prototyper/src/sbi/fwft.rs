//! SBI FWFT argument and result adaptation.

use runtime::{
    hart::supervisor_feature::SupervisorFeature,
    rustsbi::{
        self, SbiRet,
        spec::fwft::{feature_type, flags::SetFlags},
    },
};

/// Firmware Features extension.
pub(super) struct SbiFwft;

impl SbiFwft {
    fn parse_feature(feature_id: u32) -> Option<SupervisorFeature> {
        match feature_id as usize {
            feature_type::MISALIGNED_EXC_DELEG => Some(SupervisorFeature::MisalignedDelegation),
            feature_type::LANDING_PAD => Some(SupervisorFeature::LandingPad),
            feature_type::SHADOW_STACK => Some(SupervisorFeature::ShadowStack),
            feature_type::DOUBLE_TRAP => Some(SupervisorFeature::DoubleTrap),
            feature_type::PTE_AD_HW_UPDATING => Some(SupervisorFeature::PteAdUpdating),
            feature_type::POINTER_MASKING_PMLEN => Some(SupervisorFeature::PointerMasking),
            _ => None,
        }
    }
}

impl rustsbi::Fwft for SbiFwft {
    fn set(&self, feature_id: u32, value: usize, flags: usize) -> SbiRet {
        let Some(flags) = SetFlags::from_bits(flags) else {
            return SbiRet::invalid_param();
        };
        let Some(feature) = Self::parse_feature(feature_id) else {
            return SbiRet::denied();
        };
        let result = if flags.contains(SetFlags::LOCK) {
            feature.set_and_lock(value)
        } else {
            feature.set(value)
        };
        result.map_or_else(SbiRet::from, |()| SbiRet::success(0))
    }

    fn get(&self, feature_id: u32) -> SbiRet {
        let Some(feature) = Self::parse_feature(feature_id) else {
            return SbiRet::denied();
        };
        feature.get().map_or_else(SbiRet::from, SbiRet::success)
    }
}
