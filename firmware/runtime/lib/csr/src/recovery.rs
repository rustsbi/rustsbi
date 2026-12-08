//! `.ex_table` emission for recoverable CSR instructions.
//!
//! Each `.ex_table` entry stores two PC-relative `i32` offsets: the protected
//! instruction address (`2b - .`) and its recovery continuation (`3b - .`).
//! The firmware linker must retain `.ex_table`, and the machine-mode trap
//! handler must redirect `mepc` to the matched continuation without clobbering
//! live registers.

macro_rules! try_csr_asm {
    ($instruction:literal, $number:expr, $($operands:tt)*) => {{
        let faulted: usize;
        core::arch::asm!(
            "2:",
            $instruction,
            "li {faulted}, 0",
            "j 4f",
            "3:",
            "li {faulted}, 1",
            "4:",
            ".pushsection .ex_table, \"a\", @progbits",
            ".balign 4",
            ".long 2b - .",
            ".long 3b - .",
            ".popsection",
            csr = const $number,
            faulted = lateout(reg) faulted,
            $($operands)*
        );
        if faulted == 0 {
            Ok(())
        } else {
            Err($crate::AccessError::IllegalInstruction)
        }
    }};
}
pub(crate) use try_csr_asm;
