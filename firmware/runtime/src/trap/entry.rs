//! Naked machine trap entry stubs saving and restoring [`TrapFrame`].

use core::mem::offset_of;
#[cfg(target_pointer_width = "32")]
use csr::standard::isa::privileged::machine::Mstatush;
use csr::standard::isa::privileged::machine::{Mepc, Mscratch, Mstatus};

use super::frame::TrapFrame;

pub(crate) const FRAME_BYTES: usize = core::mem::size_of::<TrapFrame>().next_multiple_of(16);

pub(crate) type TrapEntryFn = unsafe extern "C" fn();

// Share the layout and restore sequence across RV32 `mstatush` availability variants.
macro_rules! trap_vector {
    ($name:ident $(, $high_field:ident = $save_high:literal)?) => {
        /// Handles a hardware machine trap using Runtime's stack and `tp` protocol.
        #[unsafe(naked)]
        #[unsafe(link_section = ".text.trap")]
        pub(crate) unsafe extern "C" fn $name() {
            core::arch::naked_asm!(
                ".balign 4",
                // A zero after the swap identifies a nested Runtime trap, which
                // must extend the interrupted stack instead of reusing its top.
                "csrrw sp, {scratch}, sp",
                "bnez sp, 2f",
                "csrr sp, {scratch}",
                "addi sp, sp, -{frame_size}",
                store!( "t0", "4", "sp"),
                "li t0, 0",
                "j 3f",
                "2:",
                "addi sp, sp, -{frame_size}",
                store!( "t0", "4", "sp"),
                "addi t0, sp, {frame_size}",
                "3:",
                store!("t0", "{runtime_stack}", "sp"),
                store!( "ra", "0", "sp"),
                store!( "gp", "2", "sp"),
                store!( "tp", "3", "sp"),
                // On entry from a payload (`t0 == stack_top != 0`), load this hart's
                // `.hart_local` base into `tp` from the stack header at `0(t0)`.
                "beqz t0, 5f",
                load!("tp", "0", "t0"),
                "5:",
                store!( "t1", "5", "sp"),
                store!( "t2", "6", "sp"),
                store!( "s0", "7", "sp"),
                store!( "s1", "8", "sp"),
                store!( "a0", "9", "sp"),
                store!( "a1", "10", "sp"),
                store!( "a2", "11", "sp"),
                store!( "a3", "12", "sp"),
                store!( "a4", "13", "sp"),
                store!( "a5", "14", "sp"),
                store!( "a6", "15", "sp"),
                store!( "a7", "16", "sp"),
                store!( "s2", "17", "sp"),
                store!( "s3", "18", "sp"),
                store!( "s4", "19", "sp"),
                store!( "s5", "20", "sp"),
                store!( "s6", "21", "sp"),
                store!( "s7", "22", "sp"),
                store!( "s8", "23", "sp"),
                store!( "s9", "24", "sp"),
                store!( "s10", "25", "sp"),
                store!( "s11", "26", "sp"),
                store!( "t3", "27", "sp"),
                store!( "t4", "28", "sp"),
                store!( "t5", "29", "sp"),
                store!( "t6", "30", "sp"),
                "csrr t0, {epc_csr}",
                store!("t0", "{epc}", "sp"),
                // A trap after clearing MDT must extend the current Runtime stack.
                "csrrw t0, {scratch}, zero",
                store!("t0", "1", "sp"),
                // Save the original status and clear MPRV (and RV64 MDT) before Rust runs.
                "li t1, {clear_status}",
                "csrrc t0, {status_csr}, t1",
                store!("t0", "{status}", "sp"),
                $(
                    concat!(".if ", $save_high),
                    "li t1, {mdt_high}",
                    "csrrc t0, {status_high_csr}, t1",
                    ".else",
                    "li t0, 0",
                    ".endif",
                    store!("t0", "{status_high}", "sp"),
                )?
                "mv a0, sp",
                "call {dispatch}",
                // Restore return state from the frame; nested traps may change live CSRs.
                load!("t0", "{epc}", "sp"),
                "csrw {epc_csr}, t0",
                $(
                    concat!(".if ", $save_high),
                    load!("t0", "{status_high}", "sp"),
                    "csrw {status_high_csr}, t0",
                    ".endif",
                )?
                load!("t0", "{status}", "sp"),
                // A return to an M-mode payload republishes its Runtime stack;
                // a nested Runtime return keeps mscratch zero.
                load!("t1", "{runtime_stack}", "sp"),
                "li t2, 3 << 11", // mstatus.MPP = M-mode
                "and t3, t0, t2",
                "beq t2, t3, 4f",
                // mret clears MPRV on a lower-mode return. Clear it before
                // reloading the frame so those loads remain M-mode accesses.
                "li t1, 1 << 17",
                "not t1, t1",
                "and t0, t0, t1",
                "addi t1, sp, {frame_size}",
                "4:",
                "csrw {scratch}, t1",
                "csrw {status_csr}, t0",
                load!( "ra", "0", "sp"),
                load!( "gp", "2", "sp"),
                load!( "tp", "3", "sp"),
                load!( "t0", "4", "sp"),
                load!( "t1", "5", "sp"),
                load!( "t2", "6", "sp"),
                load!( "s0", "7", "sp"),
                load!( "s1", "8", "sp"),
                load!( "a0", "9", "sp"),
                load!( "a1", "10", "sp"),
                load!( "a2", "11", "sp"),
                load!( "a3", "12", "sp"),
                load!( "a4", "13", "sp"),
                load!( "a5", "14", "sp"),
                load!( "a6", "15", "sp"),
                load!( "a7", "16", "sp"),
                load!( "s2", "17", "sp"),
                load!( "s3", "18", "sp"),
                load!( "s4", "19", "sp"),
                load!( "s5", "20", "sp"),
                load!( "s6", "21", "sp"),
                load!( "s7", "22", "sp"),
                load!( "s8", "23", "sp"),
                load!( "s9", "24", "sp"),
                load!( "s10", "25", "sp"),
                load!( "s11", "26", "sp"),
                load!( "t3", "27", "sp"),
                load!( "t4", "28", "sp"),
                load!( "t5", "29", "sp"),
                load!( "t6", "30", "sp"),
                load!("sp", "1", "sp"),
                "mret",
                frame_size = const FRAME_BYTES,
                epc = const offset_of!(TrapFrame, epc) / size_of::<usize>(),
                status = const offset_of!(TrapFrame, status) / size_of::<usize>(),
                $(
                    status_high = const offset_of!(TrapFrame, $high_field) / size_of::<usize>(),
                    status_high_csr = const Mstatush::NUMBER,
                    mdt_high = const Mstatush::MDT.mask(),
                )?
                runtime_stack = const offset_of!(TrapFrame, runtime_stack) / size_of::<usize>(),
                scratch = const Mscratch::NUMBER,
                epc_csr = const Mepc::NUMBER,
                status_csr = const Mstatus::NUMBER,
                clear_status = const CLEAR_STATUS,
                dispatch = sym super::dispatch::trap_dispatch,
            );
        }
    };
}

cfg_select! {
    target_arch = "riscv32" => {
        const CLEAR_STATUS: usize = Mstatus::MPRV.mask();

        macro_rules! store {
            ($reg:literal, $offset:literal, $base:literal) => {
                concat!("sw ", $reg, ", 4*(", $offset, ")(", $base, ")")
            };
        }
        macro_rules! load {
            ($reg:literal, $offset:literal, $base:literal) => {
                concat!("lw ", $reg, ", 4*(", $offset, ")(", $base, ")")
            };
        }

        trap_vector!(trap_entry, status_high = 0);
        trap_vector!(trap_entry_high, status_high = 1);
    }
    target_arch = "riscv64" => {
        const CLEAR_STATUS: usize = Mstatus::MPRV.mask() | Mstatus::MDT.mask();

        macro_rules! store {
            ($reg:literal, $offset:literal, $base:literal) => {
                concat!("sd ", $reg, ", 8*(", $offset, ")(", $base, ")")
            };
        }
        macro_rules! load {
            ($reg:literal, $offset:literal, $base:literal) => {
                concat!("ld ", $reg, ", 8*(", $offset, ")(", $base, ")")
            };
        }

        trap_vector!(trap_entry);
    }
}
