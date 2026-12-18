//! SBI Remote Fence (RFENCE) extension.
//!
//! # References
//!
//! - Specification: [RISC-V SBI RFENCE extension](https://docs.riscv.org/reference/sbi/v3.0/ext-rfence.html) —
//!   hart-mask and address-range semantics for remote fences.
//! - Specification: [RISC-V hypervisor extension](https://docs.riscv.org/reference/isa/priv/hypervisor.html) —
//!   hypervisor fence instructions and their execution requirements.

use runtime::{
    Result,
    hart::{
        HartId, HartSet, PerHartCell, Xlen,
        fence::{self, FenceOp, FlushRange},
    },
    rustsbi::{self, HartMask, SbiRet},
};

use super::{
    ipi::ValidatedHartMask,
    pmu::{self, FirmwareEvent},
};
use crate::config::{PAGE_SIZE, TLB_FLUSH_LIMIT};

/// SBI RFENCE extension adapter backed by Runtime's remote fence service.
pub(super) struct SbiRfence {
    targets: PerHartCell<HartSet>,
}

impl SbiRfence {
    pub(super) fn init() -> Result<Self> {
        fence::set_observer(record_received)?;
        Ok(Self {
            targets: PerHartCell::new(|_| HartSet::new()),
        })
    }

    fn execute_remote(&self, requester: HartId, hart_mask: HartMask, op: FenceOp) -> SbiRet {
        let (bits, base) = hart_mask.into_inner();
        let validate_targets = !matches!(
            op,
            FenceOp::Instruction | FenceOp::Supervisor { asid: None, .. }
        );
        if base != HartMask::IGNORE_MASK
            && bits.is_power_of_two()
            && requester
                .raw()
                .checked_sub(base)
                .is_some_and(|bit| bit < usize::BITS as usize && bits == 1 << bit)
        {
            let active = requester.can_receive_ipi();
            if validate_targets
                && let Err(error) =
                    Self::validate_targets(requester, active.then_some(requester), op)
            {
                return error;
            }
            if op.is_empty() {
                return SbiRet::success(0);
            }
            pmu::record(sent_event(op));
            return if !active || execute_local(op).is_ok() {
                SbiRet::success(0)
            } else {
                SbiRet::failed()
            };
        }
        self.targets.with(|targets| {
            if let Err(error) = ValidatedHartMask::collect_active_targets(hart_mask, targets) {
                return error;
            }
            if validate_targets
                && let Err(error) = Self::validate_targets(requester, targets.iter(), op)
            {
                return error;
            }
            if op.is_empty() {
                return SbiRet::success(0);
            }
            pmu::record(sent_event(op));
            if targets.is_empty() {
                return SbiRet::success(0);
            }
            if fence::flush_remote(targets, op).is_ok() {
                SbiRet::success(0)
            } else {
                SbiRet::failed()
            }
        })
    }

    fn validate_targets(
        requester: HartId,
        targets: impl IntoIterator<Item = HartId>,
        op: FenceOp,
    ) -> Result<(), SbiRet> {
        let requires_hypervisor = matches!(
            op,
            FenceOp::GuestPhysical { .. } | FenceOp::GuestVirtual { .. }
        );
        let mut has_active_target = false;
        for target in targets {
            has_active_target = true;
            if requires_hypervisor && !target.has_hypervisor() {
                return Err(SbiRet::not_supported());
            }
            op.validate_for(target.supervisor_xlen())?;
        }
        // Validate requested IDs against the caller even when no target hart is active.
        if !has_active_target {
            op.validate_for(requester.supervisor_xlen())?;
        }
        Ok(())
    }

    fn execute_range_fence(
        &self,
        hart_mask: HartMask,
        start_addr: usize,
        size: usize,
        requires_hypervisor: bool,
        build_op: impl FnOnce(FlushRange) -> FenceOp,
    ) -> SbiRet {
        let requester = HartId::current();
        if requires_hypervisor && !requester.has_hypervisor() {
            return SbiRet::not_supported();
        }
        let range = match Self::parse_flush_range(requester, start_addr, size) {
            Ok(range) => range,
            Err(error) => return error,
        };
        self.execute_remote(requester, hart_mask, build_op(range))
    }

    fn execute_guest_virtual_fence(
        &self,
        hart_mask: HartMask,
        start_addr: usize,
        size: usize,
        asid: Option<usize>,
    ) -> SbiRet {
        let requester = HartId::current();
        if !requester.has_hypervisor() {
            return SbiRet::not_supported();
        }
        let range = match Self::parse_flush_range(requester, start_addr, size) {
            Ok(range) => range,
            Err(error) => return error,
        };
        let Ok(vmid) = fence::current_guest_vmid() else {
            return SbiRet::not_supported();
        };
        self.execute_remote(
            requester,
            hart_mask,
            FenceOp::GuestVirtual { range, asid, vmid },
        )
    }

    /// Decodes an SBI RFENCE address range into a [`FlushRange`].
    fn parse_flush_range(
        requester: HartId,
        start_addr: usize,
        size: usize,
    ) -> Result<FlushRange, SbiRet> {
        if (start_addr == 0 && size == 0) || size == usize::MAX {
            return Ok(FlushRange::All);
        }
        let last = start_addr
            .checked_add(size.saturating_sub(1))
            .ok_or_else(SbiRet::invalid_address)?;
        if start_addr & (PAGE_SIZE - 1) != 0
            || (last > u32::MAX as usize && requester.supervisor_xlen() != Some(Xlen::X64))
        {
            return Err(SbiRet::invalid_address());
        }
        if size > TLB_FLUSH_LIMIT {
            return Ok(FlushRange::All);
        }
        Ok(FlushRange::Pages {
            start: start_addr,
            size,
        })
    }
}

fn record_received(op: FenceOp) {
    pmu::record(received_event(op));
}

fn execute_local(op: FenceOp) -> Result<()> {
    op.execute()?;
    record_received(op);
    Ok(())
}

const fn sent_event(op: FenceOp) -> FirmwareEvent {
    match op {
        FenceOp::Instruction => FirmwareEvent::FenceISent,
        FenceOp::Supervisor { asid: None, .. } => FirmwareEvent::SfenceVmaSent,
        FenceOp::Supervisor { asid: Some(_), .. } => FirmwareEvent::SfenceVmaAsidSent,
        FenceOp::GuestPhysical { vmid: None, .. } => FirmwareEvent::HfenceGvmaSent,
        FenceOp::GuestPhysical { vmid: Some(_), .. } => FirmwareEvent::HfenceGvmaVmidSent,
        FenceOp::GuestVirtual { asid: None, .. } => FirmwareEvent::HfenceVvmaSent,
        FenceOp::GuestVirtual { asid: Some(_), .. } => FirmwareEvent::HfenceVvmaAsidSent,
    }
}

const fn received_event(op: FenceOp) -> FirmwareEvent {
    match op {
        FenceOp::Instruction => FirmwareEvent::FenceIReceived,
        FenceOp::Supervisor { asid: None, .. } => FirmwareEvent::SfenceVmaReceived,
        FenceOp::Supervisor { asid: Some(_), .. } => FirmwareEvent::SfenceVmaAsidReceived,
        FenceOp::GuestPhysical { vmid: None, .. } => FirmwareEvent::HfenceGvmaReceived,
        FenceOp::GuestPhysical { vmid: Some(_), .. } => FirmwareEvent::HfenceGvmaVmidReceived,
        FenceOp::GuestVirtual { asid: None, .. } => FirmwareEvent::HfenceVvmaReceived,
        FenceOp::GuestVirtual { asid: Some(_), .. } => FirmwareEvent::HfenceVvmaAsidReceived,
    }
}

impl rustsbi::Fence for SbiRfence {
    fn remote_fence_i(&self, hart_mask: HartMask) -> SbiRet {
        self.execute_remote(HartId::current(), hart_mask, FenceOp::Instruction)
    }

    fn remote_sfence_vma(&self, hart_mask: HartMask, start_addr: usize, size: usize) -> SbiRet {
        self.execute_range_fence(hart_mask, start_addr, size, false, |range| {
            FenceOp::Supervisor { range, asid: None }
        })
    }

    fn remote_sfence_vma_asid(
        &self,
        hart_mask: HartMask,
        start_addr: usize,
        size: usize,
        asid: usize,
    ) -> SbiRet {
        self.execute_range_fence(hart_mask, start_addr, size, false, |range| {
            FenceOp::Supervisor {
                range,
                asid: Some(asid),
            }
        })
    }

    fn remote_hfence_gvma_vmid(
        &self,
        hart_mask: HartMask,
        start_addr: usize,
        size: usize,
        vmid: usize,
    ) -> SbiRet {
        self.execute_range_fence(hart_mask, start_addr, size, true, |range| {
            FenceOp::GuestPhysical {
                range,
                vmid: Some(vmid),
            }
        })
    }

    fn remote_hfence_gvma(&self, hart_mask: HartMask, start_addr: usize, size: usize) -> SbiRet {
        self.execute_range_fence(hart_mask, start_addr, size, true, |range| {
            FenceOp::GuestPhysical { range, vmid: None }
        })
    }

    fn remote_hfence_vvma_asid(
        &self,
        hart_mask: HartMask,
        start_addr: usize,
        size: usize,
        asid: usize,
    ) -> SbiRet {
        self.execute_guest_virtual_fence(hart_mask, start_addr, size, Some(asid))
    }

    fn remote_hfence_vvma(&self, hart_mask: HartMask, start_addr: usize, size: usize) -> SbiRet {
        self.execute_guest_virtual_fence(hart_mask, start_addr, size, None)
    }
}
