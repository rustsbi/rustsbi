//! Inter-processor interrupts and firmware IPI delivery.

use super::pmu::{self, FirmwareEvent};
use runtime::{
    Result,
    hart::{HartId, HartSet},
    ipi::{self, IpiEvent},
    rustsbi::{HartMask, Ipi, SbiRet},
};

/// SBI hart mask whose selected hardware hart IDs have been validated against
/// Runtime's enabled hart topology.
#[derive(Clone, Copy)]
pub(super) struct ValidatedHartMask(HartMask);

impl ValidatedHartMask {
    /// Validates an SBI hart mask without iterating over all enabled harts.
    pub(super) fn parse(hart_mask: HartMask) -> Result<Self, SbiRet> {
        let (mask, base) = hart_mask.into_inner();
        if base != HartMask::IGNORE_MASK {
            for bit in HartMask::from_mask_base(mask, 0) {
                let raw = base.checked_add(bit).ok_or_else(SbiRet::invalid_param)?;
                HartId::from_raw(raw).map_err(|_| SbiRet::invalid_param())?;
            }
        }
        Ok(Self(hart_mask))
    }

    /// Validates `hart_mask` and fills `targets` with enabled, IPI-capable target harts.
    pub(super) fn collect_active_targets(
        hart_mask: HartMask,
        targets: &mut HartSet,
    ) -> Result<(), SbiRet> {
        targets.clear();
        let (mask, base) = hart_mask.into_inner();
        if base == HartMask::IGNORE_MASK {
            targets.extend(HartId::all().filter(|hart| hart.can_receive_ipi()));
            return Ok(());
        }
        for bit in HartMask::from_mask_base(mask, 0) {
            let raw = base.checked_add(bit).ok_or_else(SbiRet::invalid_param)?;
            let hart = HartId::from_raw(raw).map_err(|_| SbiRet::invalid_param())?;
            if hart.can_receive_ipi() {
                targets.insert(hart);
            }
        }
        Ok(())
    }

    /// Iterates over enabled, IPI-capable target harts matching this mask.
    pub(super) fn active_targets(self) -> impl Iterator<Item = HartId> {
        let hart_mask = self.0;
        HartId::all().filter(move |hart| hart_mask.has_bit(hart.raw()) && hart.can_receive_ipi())
    }
}

/// SBI IPI extension backed by Runtime's initialized IPI service.
pub(super) struct SbiIpi;

impl SbiIpi {
    /// Registers the supervisor software-interrupt delivery handler and returns the extension.
    pub(super) fn init() -> Result<Self> {
        ipi::register(IpiEvent::Supervisor, handle_supervisor_ipi)?;
        Ok(Self)
    }
}

fn handle_supervisor_ipi(_hart: HartId) {
    pmu::record(FirmwareEvent::IpiReceived);
    ipi::set_supervisor_pending();
}

impl Ipi for SbiIpi {
    #[inline]
    fn send_ipi(&self, hart_mask: HartMask) -> SbiRet {
        // A concrete single-bit mask identifies one target without a topology scan.
        let (bits, base) = hart_mask.into_inner();
        if base != HartMask::IGNORE_MASK && bits.is_power_of_two() {
            let Some(target) = base
                .checked_add(bits.trailing_zeros() as usize)
                .and_then(|raw| HartId::from_raw(raw).ok())
            else {
                return SbiRet::invalid_param();
            };
            pmu::record(FirmwareEvent::IpiSent);
            if !target.can_receive_ipi() {
                return SbiRet::success(0);
            }
            return ipi::send(IpiEvent::Supervisor, [target])
                .map_or(SbiRet::failed(), |_| SbiRet::success(0));
        }
        let targets = match ValidatedHartMask::parse(hart_mask) {
            Ok(mask) => mask,
            Err(error) => return error,
        };
        pmu::record(FirmwareEvent::IpiSent);
        if hart_mask.is_empty() {
            return SbiRet::success(0);
        }
        ipi::send(IpiEvent::Supervisor, targets.active_targets())
            .map_or(SbiRet::failed(), |_| SbiRet::success(0))
    }
}
