//! SBI Remote Fence (RFENCE) extension.
//!
//! # References
//!
//! - Specification: [RISC-V SBI RFENCE extension](https://docs.riscv.org/reference/sbi/v3.0/ext-rfence.html) —
//!   hart-mask and address-range semantics for remote fences.
//! - Specification: [RISC-V hypervisor extension](https://docs.riscv.org/reference/isa/priv/hypervisor.html) —
//!   hypervisor fence instructions and their execution requirements.

mod flusher;

use runtime::{
    Result,
    hart::{
        HartId, Xlen,
        fence::{self, FenceOp, FlushRange},
    },
    ipi::Ipi,
    rustsbi::{self, HartMask, SbiRet},
};

use self::flusher::FenceFlusher;
use crate::cfg::{PAGE_SIZE, TLB_FLUSH_LIMIT};
use crate::sbi::{
    features,
    ipi::ValidatedHartMask,
    pmu::{self, FirmwareEvent},
};

/// SBI RFENCE extension adapter backed by [`FenceFlusher`].
pub(super) struct SbiRfence {
    flusher: &'static FenceFlusher,
}

impl SbiRfence {
    pub(super) fn init(ipi: &'static Ipi) -> Result<Self> {
        Ok(Self {
            flusher: FenceFlusher::init(ipi)?,
        })
    }

    fn execute_remote(&self, requester: HartId, hart_mask: HartMask, op: FenceOp) -> SbiRet {
        let mask = match ValidatedHartMask::parse(hart_mask) {
            Ok(mask) => mask,
            Err(error) => return error,
        };
        if !matches!(
            op,
            FenceOp::Instruction | FenceOp::Supervisor { asid: None, .. }
        ) && let Err(error) = Self::validate_targets(requester, mask, op)
        {
            return error;
        }
        if op.is_empty() {
            return SbiRet::success(0);
        }
        pmu::record(sent_event(op));
        let (bits, base) = hart_mask.into_inner();
        if bits == 0 && base != HartMask::IGNORE_MASK {
            return SbiRet::success(0);
        }
        if self.flusher.flush(requester, op, mask.active_targets()) {
            SbiRet::success(0)
        } else {
            SbiRet::failed()
        }
    }

    fn validate_targets(
        requester: HartId,
        mask: ValidatedHartMask,
        op: FenceOp,
    ) -> Result<(), SbiRet> {
        let requires_hypervisor = matches!(
            op,
            FenceOp::GuestPhysical { .. } | FenceOp::GuestVirtual { .. }
        );
        let mut has_active_target = false;
        for target in mask.active_targets() {
            has_active_target = true;
            if requires_hypervisor && !features::has_hypervisor(target) {
                return Err(SbiRet::not_supported());
            }
            op.validate_for(features::supervisor_xlen(target))?;
        }
        // Validate requested IDs against the caller even when no target hart is active.
        if !has_active_target {
            op.validate_for(features::supervisor_xlen(requester))?;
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
        let Ok(requester) = HartId::current() else {
            return SbiRet::failed();
        };
        if requires_hypervisor && !features::has_hypervisor(requester) {
            return SbiRet::not_supported();
        }
        let range =
            match Self::parse_flush_range(features::supervisor_xlen(requester), start_addr, size) {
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
        let Ok(requester) = HartId::current() else {
            return SbiRet::failed();
        };
        if !features::has_hypervisor(requester) {
            return SbiRet::not_supported();
        }
        let range =
            match Self::parse_flush_range(features::supervisor_xlen(requester), start_addr, size) {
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
        xlen: Option<Xlen>,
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
            || (last > u32::MAX as usize && xlen != Some(Xlen::X64))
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
        let Ok(requester) = HartId::current() else {
            return SbiRet::failed();
        };
        self.execute_remote(requester, hart_mask, FenceOp::Instruction)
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
