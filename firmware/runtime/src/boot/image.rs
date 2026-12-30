//! Embedded next-stage binary container for the `.payload` section.

use core::cell::UnsafeCell;

use crate::{
    Result,
    memory::{PhysAddr, PhysAddrRange},
};

/// The relocated extent of a statically embedded payload.
#[derive(Clone, Copy)]
pub struct EmbeddedPayload {
    pub(super) range: PhysAddrRange,
}

/// An embedded image that firmware passes to the next stage.
///
/// The bytes use [`UnsafeCell`] because the next stage may modify them. The
/// firmware can obtain only their address, so it cannot retain a Rust
/// reference that conflicts with those later writes.
#[repr(C, align(16))]
pub struct EmbeddedImage<const N: usize> {
    bytes: UnsafeCell<[u8; N]>,
}

impl<const N: usize> EmbeddedImage<N> {
    /// Creates an embedded image containing `bytes`.
    pub const fn new(bytes: [u8; N]) -> Self {
        Self {
            bytes: UnsafeCell::new(bytes),
        }
    }

    /// Binds the handoff to the complete image without exposing its bytes.
    pub fn payload(&'static self) -> Result<EmbeddedPayload> {
        Ok(EmbeddedPayload {
            range: PhysAddrRange::from_start_len(self.address(), N)?,
        })
    }

    /// Returns the size of the embedded image in bytes.
    #[inline]
    pub const fn size(&self) -> usize {
        N
    }

    /// Returns the post-relocation physical address passed to the next stage.
    #[inline]
    pub fn address(&self) -> PhysAddr {
        let address = core::hint::black_box(self.bytes.get().cast::<u8>() as usize);
        PhysAddr::new(address)
    }
}

// SAFETY: The safe interface never exposes a Rust reference to `bytes` and
// never reads or writes them. It only reports the storage address.
unsafe impl<const N: usize> Sync for EmbeddedImage<N> {}
