//! Physical memory coordinates, bounded access handles, and I/O ordering barriers.
//!
//! [`PhysAddr`] and [`PhysAddrRange`] represent unvalidated physical geometry.
//! [`MmioRegion`] provides volatile access to hardware register windows outside
//! RAM, firmware, and reservations. [`ShmemRegion`] provides bounded 32-bit word
//! access to platform-reported shared memory. Both allocate non-overlapping
//! ranges from the same coldboot allocator. [`SupervisorRam`]
//! provides shared, bounds-checked byte access to unreserved supervisor RAM.

mod address;
mod image;
mod map;
mod mmio;
mod range;
mod resources;
mod shmem;
mod supervisor;

pub use crate::instruction::fence_all as io_barrier;
pub use address::PhysAddr;
pub(crate) use image::LinkedImage;
pub(crate) use map::{MemoryReservation, PhysicalMemoryMap, ReservationKind};
pub use mmio::{MmioRegion, MmioValue};
pub use range::{PhysAddrRange, RegRange};
pub(crate) use resources::DeviceMemoryAllocator;
pub use shmem::ShmemRegion;
pub use supervisor::SupervisorRam;
pub(crate) use supervisor::{SupervisorMap, read_external_byte, write_external_byte};
