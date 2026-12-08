//! Runtime support for RustSBI firmware.
//!
//! Runtime encapsulates M-mode privilege transitions, PMP, FDT validation,
//! non-overlapping MMIO allocation, and per-hart hardware capabilities so
//! policy firmware crates stay in safe Rust.

#![no_std]
#![feature(never_type)]
#![warn(missing_docs)]
#![feature(alloc_error_handler, negative_impls, riscv_ext_intrinsics)]

#[cfg(not(any(target_arch = "riscv32", target_arch = "riscv64")))]
compile_error!("rustsbi-firmware-runtime requires a RISC-V target");

extern crate alloc;

pub mod boot;
mod device_tree;
pub mod hart;
pub mod heap;
mod instruction;
pub mod ipi;
pub mod irq;
pub mod memory;
mod pmp;
pub mod soc;
pub mod sse;
pub mod sync;
pub mod timer;
pub mod trap;

pub use macros::{embed_image, entry, sbi_policy};
pub use rustsbi;
pub use rustsbi::spec::binary::Error;

/// Result type returned by Runtime operations.
pub type Result<T, E = Error> = core::result::Result<T, E>;

/// Internal macro-support items. Not part of Runtime's public API.
#[doc(hidden)]
pub mod __private {
    pub use crate::{
        boot::{
            entry::{BootArgs, boot_hart, bootstrap_boot_hart},
            stack::BootStack,
        },
        hart::topology::locate_stack,
        instruction::halt_hart,
        sync::Once,
    };
}
