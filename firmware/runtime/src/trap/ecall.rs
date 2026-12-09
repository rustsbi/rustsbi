//! SBI `ecall` dispatch, RV32 argument widening, and SSE completion handoff.

use riscv_csr_spec::standard::isa::values::xlen::Xlen;

use super::frame::TrapFrame;
use crate::{irq::DisabledLocalIrqGuard, rustsbi::SbiRet};

// The firmware supplies this symbol through `#[runtime::sbi_policy]`.
// Both crates use the same Rust ABI and SBI types in the final firmware.
unsafe extern "Rust" {
    fn __rustsbi_runtime_handle_ecall(
        extension: usize,
        function: usize,
        args: [usize; 6],
    ) -> Option<SbiRet>;
}

pub(super) fn handle(frame: &mut TrapFrame, xlen: Xlen, irq: &DisabledLocalIrqGuard) {
    let regs = &mut frame.general;
    let (extension, function) = (regs.a7, regs.a6);
    let args = [regs.a0, regs.a1, regs.a2, regs.a3, regs.a4, regs.a5];
    let args = if xlen != Xlen::NATIVE {
        widen_rv32_args(extension, function, args)
    } else {
        args
    };
    // SAFETY: The firmware's `sbi_policy` symbol has the declared ABI.
    let Some(ret) = (unsafe { __rustsbi_runtime_handle_ecall(extension, function, args) }) else {
        // SAFETY: `halt_hart` stops this hart without accessing memory or returning.
        unsafe { crate::instruction::halt_hart() }
    };
    if let Some(saved) = crate::sse::take_staged_completion(irq) {
        super::sse::complete(frame, xlen, saved);
        return;
    }
    let regs = &mut frame.general;
    (regs.a0, regs.a1) = match xlen {
        Xlen::X32 => (ret.error as i32 as usize, ret.value as i32 as usize),
        Xlen::X64 => (ret.error, ret.value),
    };
    frame.advance_pc(4, xlen);
}

/// Converts an RV32 SBI call's arguments to the RV64 policy's register widths.
///
/// The [SBI binary encoding](https://docs.riscv.org/reference/sbi/v3.0/binary-encoding.html)
/// places the low word of a double-width value first. Individual extensions
/// define which all-ones arguments must remain all ones after widening.
fn widen_rv32_args(extension: usize, function: usize, args: [usize; 6]) -> [usize; 6] {
    use crate::rustsbi::spec::{cppc, dbcn, dbtr, mpxy, nacl, pmu, rfnc, spi, sse, sta, time};

    const ALL: usize = u32::MAX as usize;
    let mut args = args.map(|word| word as u32 as usize);
    let pair = |i: usize| (args[i] as u64 | ((args[i + 1] as u64) << 32)) as usize;
    match (extension, function) {
        (time::EID_TIME, time::SET_TIMER) => args[0] = pair(0),
        (cppc::EID_CPPC, cppc::WRITE) => args[1] = pair(1),
        (pmu::EID_PMU, pmu::COUNTER_CONFIG_MATCHING) => args[4] = pair(4),
        (pmu::EID_PMU, pmu::COUNTER_START) => args[3] = pair(3),
        (pmu::EID_PMU, pmu::SNAPSHOT_SET_SHMEM)
        | (sta::EID_STA, sta::SET_SHMEM)
        | (dbtr::EID_DBTR, dbtr::SET_SHMEM)
        | (mpxy::EID_MPXY, mpxy::SET_SHMEM)
        | (nacl::EID_NACL, nacl::SET_SHMEM) => {
            let address = if args[..2] == [ALL, ALL] {
                [usize::MAX; 2]
            } else {
                [pair(0), 0]
            };
            args[..2].copy_from_slice(&address);
        }
        (pmu::EID_PMU, pmu::EVENT_GET_INFO) => {
            args[0] = pair(0);
            args[1] = 0;
        }
        (dbcn::EID_DBCN, dbcn::CONSOLE_READ | dbcn::CONSOLE_WRITE) => {
            args[1] = pair(1);
            args[2] = 0;
        }
        (sse::EID_SSE, sse::READ_ATTRS | sse::WRITE_ATTRS) => {
            args[3] = pair(3);
            args[4] = 0;
        }
        (spi::EID_SPI, spi::SEND_IPI) | (rfnc::EID_RFNC, _) => {
            if args[1] == ALL {
                args[1] = usize::MAX;
            }
            if extension == rfnc::EID_RFNC && args[3] == ALL {
                args[3] = usize::MAX;
            }
        }
        (nacl::EID_NACL, nacl::SYNC_CSR | nacl::SYNC_HFENCE) if args[0] == ALL => {
            args[0] = usize::MAX;
        }
        _ => {}
    }
    args
}
