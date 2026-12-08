#![deny(unsafe_code)]
#![feature(array_try_from_fn)]
#![feature(never_type)]
#![no_std]
#![no_main]

extern crate alloc;
#[macro_use]
extern crate log;

mod board;
mod boot;
mod config;
mod devicetree;
mod driver;
mod heap;
mod panic;
mod sbi;

use runtime::{
    boot::{BootInfo, ColdbootHandoff},
    entry,
    hart::IsaExtensions,
};

#[entry(
    stack_size = crate::config::STACK_SIZE_PER_HART,
    hart_capacity = crate::config::HART_CAPACITY,
    link_start = crate::config::SBI_LINK_START_ADDRESS,
    config = crate::config::boot_config,
    warm_boot = warm_boot,
)]
fn main(boot: &BootInfo) -> ColdbootHandoff {
    boot::cold_boot(boot).unwrap_or_else(|error| {
        error!("Failed to initialize the boot hart: {error}");
        panic::halt_forever()
    })
}

fn warm_boot() -> IsaExtensions {
    boot::warm_boot().unwrap_or_else(|error| {
        error!("Failed to initialize the hart: {error}");
        panic::halt_forever()
    })
}
