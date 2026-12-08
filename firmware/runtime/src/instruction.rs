//! RISC-V instructions used by firmware for synchronization, idle waits, and fail-stop halting.
//!
//! [FENCE](https://docs.riscv.org/reference/isa/v20260120/unpriv/rv32.html#fence),
//! [FENCE.I](https://docs.riscv.org/reference/isa/v20260120/unpriv/zifencei.html) and
//! [WFI](https://docs.riscv.org/reference/isa/v20260120/priv/machine.html#wfi).

#[cfg(target_arch = "riscv32")]
pub(crate) use core::arch::riscv32 as arch;
#[cfg(target_arch = "riscv64")]
pub(crate) use core::arch::riscv64 as arch;

/// Orders all predecessor memory and device accesses before all successor
/// accesses (`fence iorw, iorw`).
#[inline(always)]
pub fn fence_all() {
    // SAFETY: `fence iorw, iorw` (`0x0ff`) is an unprivileged ordering barrier.
    unsafe {
        core::arch::asm!(
            ".insn i 0x0f, 0, x0, x0, 0x0ff",
            options(nostack, preserves_flags),
        );
    }
}

/// All memory and device ordering bits for legacy `instruction::fence` callers.
pub const ALL: u8 = 0x0f;

/// Orders memory and device accesses using a full `fence iorw, iorw` barrier.
#[inline(always)]
pub fn fence(_predecessor: u8, _successor: u8) {
    fence_all();
}

/// Orders ordinary memory writes before device outputs (`fence w, o`).
#[inline(always)]
pub(crate) fn fence_wo() {
    // SAFETY: `fence w, o` (`0x014`) is an unprivileged ordering barrier.
    unsafe {
        core::arch::asm!(
            ".insn i 0x0f, 0, x0, x0, 0x014",
            options(nostack, preserves_flags),
        );
    }
}

/// Synchronizes instruction fetches on this hart with stores already visible to it.
///
/// This instruction traps if the hart does not implement Zifencei.
#[inline]
pub(crate) fn fence_i() {
    // SAFETY: FENCE.I synchronizes this hart's instruction fetches.
    unsafe { arch::fence_i() };
}

/// Hints that the hart may stall until an interrupt needs servicing.
///
/// WFI may resume for any reason, including immediately. Recheck the wake
/// condition after it returns. Restricted execution may raise an exception.
#[inline]
pub fn wait_for_interrupt() {
    // SAFETY: WFI only hints that this hart may stall.
    unsafe { arch::wfi() };
}

/// Masks machine interrupts and stops the calling hart forever without touching memory.
///
/// Installed as the stack-independent early trap vector before per-hart setup.
///
/// # Safety
///
/// Caller must run in M-mode and accept that the current hart stops executing
/// permanently with all machine interrupts masked.
#[unsafe(naked)]
#[unsafe(link_section = ".text.entry")]
pub unsafe extern "C" fn halt_hart() -> ! {
    core::arch::naked_asm!(".balign 4", "csrw mie, zero", "1:", "wfi", "j 1b");
}

core::arch::global_asm!(
    ".macro TRY_SFENCE name, insn",
    ".balign 4",
    "\\name:",
    "1: \\insn",
    "   li a0, 0",
    "   ret",
    "2: li a0, 1",
    "   ret",
    "   .pushsection .ex_table, \"a\", @progbits",
    "   .balign 4",
    "   .long 1b - .",
    "   .long 2b - .",
    "   .popsection",
    ".endm",
    "TRY_SFENCE __rustsbi_try_sfence_vma_all, \"sfence.vma x0, x0\"",
    "TRY_SFENCE __rustsbi_try_sfence_vma_asid, \"sfence.vma x0, a0\"",
    "TRY_SFENCE __rustsbi_try_sfence_vma_vaddr, \"sfence.vma a0, x0\"",
    "TRY_SFENCE __rustsbi_try_sfence_vma_vaddr_asid, \"sfence.vma a0, a1\"",
    ".purgem TRY_SFENCE",
);

unsafe extern "C" {
    fn __rustsbi_try_sfence_vma_all() -> usize;
    fn __rustsbi_try_sfence_vma_asid(asid: usize) -> usize;
    fn __rustsbi_try_sfence_vma_vaddr(vaddr: usize) -> usize;
    fn __rustsbi_try_sfence_vma_vaddr_asid(vaddr: usize, asid: usize) -> usize;
}

/// Executes `SFENCE.VMA` and returns `false` if the hart traps on it as illegal.
#[inline]
pub(crate) fn try_sfence_vma(
    address: Option<usize>,
    asid: Option<usize>,
    _irq: &crate::irq::DisabledLocalIrqGuard,
) -> bool {
    // SAFETY: Local IRQs are masked and `.ex_table` handles illegal-instruction traps.
    let faulted = unsafe {
        match (address, asid) {
            (None, None) => __rustsbi_try_sfence_vma_all(),
            (None, Some(asid)) => __rustsbi_try_sfence_vma_asid(asid),
            (Some(vaddr), None) => __rustsbi_try_sfence_vma_vaddr(vaddr),
            (Some(vaddr), Some(asid)) => __rustsbi_try_sfence_vma_vaddr_asid(vaddr, asid),
        }
    };
    faulted == 0
}

/// Synchronizes local address-translation state after a PMP or translation-control update.
pub(crate) fn synchronize_translations(irq: &crate::irq::DisabledLocalIrqGuard) {
    use csr::{Read, standard::isa::privileged::machine::Misa};

    let isa = Misa::read();
    if isa.has_extension('S') {
        let _ = try_sfence_vma(None, None, irq);
    }
    if isa.has_extension('H') {
        // SAFETY: The H extension is present on the current hart.
        unsafe { arch::hfence_gvma_all() };
    }
}
