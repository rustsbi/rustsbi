//! Access to physical memory described by the boot device tree.
//!
//! The boot hart takes the [`MemoryRegistry`] from [`crate::PlatformDescription`]
//! to bind non-overlapping device register windows.
//! Handoff writes the next stage's device tree before releasing [`SupervisorMemory`],
//! whose physical ranges exclude platform reservations and the complete firmware image.
//! [`HandoffBuffer`] holds linked bytes whose ownership passes to the next
//! stage without retaining a Rust reference to their contents.

mod address;
mod handoff;
mod image;
mod map;
mod mmio;
mod range;
mod registry;
mod supervisor;

pub use crate::instruction::fence_all as io_barrier;
pub use address::PhysAddr;
pub use handoff::HandoffBuffer;
pub(crate) use image::LinkedImage;
pub(crate) use map::PhysicalMemoryMap;
pub(crate) use mmio::MmioAllocator;
pub use mmio::{MmioRegion, MmioValue};
pub use range::{PhysAddrRange, RegRange};
pub use registry::MemoryRegistry;
pub(crate) use supervisor::{SupervisorMap, write_external_byte};
pub use supervisor::{SupervisorMemory, SupervisorRam};
