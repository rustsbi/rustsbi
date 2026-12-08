//! Linker-collected exception table (`.ex_table`) for recoverable M-mode faults.
//!
//! Each entry stores two PC-relative `i32` offsets: the faulting instruction
//! and its recovery continuation. On an M-mode synchronous exception, the trap
//! dispatcher looks up `mepc` and redirects execution to the matched recovery
//! PC without modifying general-purpose registers.

use core::mem::size_of;

#[repr(C)]
struct ExTableItem {
    insn: i32,
    recovery: i32,
}

impl ExTableItem {
    #[inline]
    fn insn_pc(&self) -> usize {
        (&raw const self.insn as usize).wrapping_add_signed(self.insn as isize)
    }

    #[inline]
    fn recovery_pc(&self) -> usize {
        (&raw const self.recovery as usize).wrapping_add_signed(self.recovery as isize)
    }
}

/// Lookup interface for the firmware's `.ex_table` section.
pub(crate) struct ExTable;

impl ExTable {
    /// Returns the recovery continuation PC for `pc`, if registered in `.ex_table`.
    pub(crate) fn find_recovery_pc(pc: usize) -> Option<usize> {
        unsafe extern "C" {
            static __ex_table_start: ExTableItem;
            static __ex_table_end: ExTableItem;
        }
        let start = &raw const __ex_table_start;
        let bytes = (&raw const __ex_table_end as usize) - start as usize;
        // SAFETY: The linker script retains 4-byte aligned `ExTableItem` entries
        // in `.rodata` between `__ex_table_start` and `__ex_table_end`.
        let entries =
            unsafe { core::slice::from_raw_parts(start, bytes / size_of::<ExTableItem>()) };
        entries
            .iter()
            .find(|item| item.insn_pc() == pc)
            .map(ExTableItem::recovery_pc)
    }
}
