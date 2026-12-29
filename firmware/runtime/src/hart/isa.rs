//! Per-hart ISA capability snapshots and device-tree ISA extension flags.

use bitflags::bitflags;
use core::sync::atomic::{AtomicU8, Ordering};
#[cfg(target_pointer_width = "64")]
use csr::standard::isa::privileged::machine::Mstatus;
use csr::{Read, ReadMode, standard::isa::privileged::machine::Misa};

use super::{HartId, Xlen, hart_local};

const SXL_MASK: u8 = 0b11;
const HAS_HYPERVISOR: u8 = 1 << 2;
const INITIALIZED: u8 = 1 << 3;
const HAS_COMPRESSED: u8 = 1 << 4;

bitflags! {
    /// Per-hart ISA extensions declared in the boot device tree.
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct IsaExtensions: u32 {
        /// Compressed instructions (`C`).
        const C = 1 << 0;
        /// Compressed integer instructions (`Zca`).
        const ZCA = 1 << 1;
        /// Machine-level Advanced Interrupt Architecture (`Smaia`).
        const SMAIA = 1 << 2;
        /// Exception on page-table A/D faults (`Svade`).
        const SVADE = 1 << 3;
        /// Hardware page-table A/D updating (`Svadu`).
        const SVADU = 1 << 4;
        /// Page-based memory types (`Svpbmt`).
        const SVPBMT = 1 << 5;
        /// Cache-block management instructions (`Zicbom`).
        const ZICBOM = 1 << 6;
        /// Cache-block zero instructions (`Zicboz`).
        const ZICBOZ = 1 << 7;
        /// Entropy source `seed` CSR (`Zkr`).
        const ZKR = 1 << 8;
    }
}

impl IsaExtensions {
    /// Reports whether the hart declares compressed instructions (`C` or `Zca`).
    #[inline]
    pub const fn supports_compressed(self) -> bool {
        self.intersects(Self::C.union(Self::ZCA))
    }
}

/// Architectural ISA capabilities observed for a hart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HartIsa {
    supervisor_xlen: Option<Xlen>,
    has_hypervisor: bool,
}

impl HartIsa {
    /// Returns this hart's effective S-mode XLEN, or `None` if S-mode is absent.
    #[inline]
    pub const fn supervisor_xlen(self) -> Option<Xlen> {
        self.supervisor_xlen
    }

    /// Returns whether this hart reported the H extension in `misa`.
    #[inline]
    pub const fn has_hypervisor(self) -> bool {
        self.has_hypervisor
    }

    /// Reads the current hart's live `misa` and supervisor register width.
    pub(crate) fn read_current() -> Self {
        Self::from_misa(Misa::read())
    }

    /// Extracts supervisor XLEN and H-extension presence from a `misa` snapshot.
    pub(crate) fn from_misa(isa: Misa<ReadMode>) -> Self {
        let supervisor_xlen = if !isa.has_extension('S') {
            None
        } else {
            #[cfg(target_pointer_width = "64")]
            {
                Mstatus::read().get(Mstatus::SXL).ok()
            }
            #[cfg(target_pointer_width = "32")]
            {
                Some(Xlen::X32)
            }
        };
        Self {
            supervisor_xlen,
            has_hypervisor: isa.has_extension('H'),
        }
    }

    fn encode(self) -> u8 {
        let mut bits = INITIALIZED;
        if self.has_hypervisor {
            bits |= HAS_HYPERVISOR;
        }
        if let Some(xlen) = self.supervisor_xlen {
            bits |= xlen.bits() as u8;
        }
        bits
    }

    #[inline]
    fn decode(bits: u8) -> Option<Self> {
        if bits & INITIALIZED == 0 {
            return None;
        }
        Some(Self {
            supervisor_xlen: Xlen::try_from(usize::from(bits & SXL_MASK)).ok(),
            has_hypervisor: bits & HAS_HYPERVISOR != 0,
        })
    }
}

struct IsaState(AtomicU8);

hart_local! {
    static ISA: IsaState = IsaState::new();
}

impl IsaState {
    const fn new() -> Self {
        Self(AtomicU8::new(0))
    }

    fn store(&self, isa: Misa<ReadMode>) {
        let compressed = isa.has_extension('C');
        let mut bits = HartIsa::from_misa(isa).encode();
        if compressed {
            bits |= HAS_COMPRESSED;
        }
        self.0.store(bits, Ordering::Release);
    }

    #[inline]
    fn load(&self, ordering: Ordering) -> Option<HartIsa> {
        HartIsa::decode(self.0.load(ordering))
    }
}

impl HartId {
    /// Returns this hart's observed ISA snapshot once it has entered Runtime.
    #[inline]
    pub fn isa(self) -> Option<HartIsa> {
        ISA.get(self).load(Ordering::Acquire)
    }

    #[inline]
    fn current_isa() -> Option<HartIsa> {
        // Only this hart writes its own snapshot. Remote readers still acquire it.
        ISA.current().load(Ordering::Relaxed)
    }

    /// Returns the current hart's cached supervisor XLEN after Runtime bootstrap.
    #[inline]
    pub fn current_supervisor_xlen() -> Option<Xlen> {
        Self::current_isa().and_then(HartIsa::supervisor_xlen)
    }

    /// Reports whether the current hart has the H extension.
    #[inline]
    pub(crate) fn current_has_hypervisor() -> bool {
        Self::current_isa().is_some_and(HartIsa::has_hypervisor)
    }

    /// Reports whether this hart has completed Runtime hardware initialization.
    #[inline]
    pub fn is_booted(self) -> bool {
        self.isa().is_some()
    }

    /// Returns this hart's effective S-mode XLEN once observed, or `None` if
    /// the hart has not entered Runtime or lacks S-mode.
    #[inline]
    pub fn supervisor_xlen(self) -> Option<Xlen> {
        self.isa().and_then(HartIsa::supervisor_xlen)
    }

    /// Returns whether this hart has entered Runtime and reported the H extension.
    #[inline]
    pub fn has_hypervisor(self) -> bool {
        self.isa().is_some_and(HartIsa::has_hypervisor)
    }

    /// Before a hart leaves reset, only the firmware's minimum ISA is known.
    pub(crate) fn instruction_alignment(self) -> usize {
        let bits = ISA.get(self).0.load(Ordering::Acquire);
        let compressed = if bits & INITIALIZED == 0 {
            cfg!(any(target_feature = "c", target_feature = "zca"))
        } else {
            bits & HAS_COMPRESSED != 0
        };
        if compressed { 2 } else { 4 }
    }
}

pub(crate) fn init_current(isa: Misa<ReadMode>) {
    ISA.current().store(isa);
}

/// A hart can implement Zca without reporting the full C extension in `misa`.
pub(crate) fn apply_declared_isa(extensions: IsaExtensions) {
    if extensions.supports_compressed() {
        ISA.current().0.fetch_or(HAS_COMPRESSED, Ordering::Release);
    }
}
