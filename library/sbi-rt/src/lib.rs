//! RISC-V SBI runtime primitives library.
//!
//! `sbi-rt` provides fundamental runtime primitives for the RISC-V Supervisor Binary
//! Interface (SBI), wrapping low-level SBI calls in safe Rust interfaces that return
//! `SbiRet` results.
//!
//! All the `SbiRet` types returned by SBI call functions of this crate are `SbiRet<usize>`,
//! representing the pointer width of the current RISC-V SBI platform.
//! Those calls only works at RISC-V targets when building supervisor software
//! (e.g. kernels or hypervisors); it builds under non-RISC-V targets but for tests
//! or `cargo fix` purposes only.
#![no_std]
#![deny(missing_docs)]
#![cfg_attr(docsrs, feature(doc_cfg))]

// §3
mod binary;
// §4
mod base;
// §5
#[cfg(feature = "legacy")]
#[cfg_attr(docsrs, doc(cfg(feature = "legacy")))]
pub mod legacy;
// §6
mod time;
// §7
mod spi;
// §8
mod rfnc;
// §9
mod hsm;
// §10
mod srst;
// §11
mod pmu;
// §12
mod dbcn;
// §13
mod susp;
// §14
mod cppc;
// §15
mod nacl;
// §16
mod sta;
// §17
mod sse;
// §18
mod fwft;
// §19
mod dbtr;
// §20
mod mpxy;

pub use sbi_spec::{
    base::Version,
    binary::{CounterMask, HartMask, Physical, SbiRet, SharedPtr},
};

// module `binary` includes crate-local `sbi_call_*` functions and is thus not re-exported
// into the library root.

pub use base::*;
pub use cppc::*;
pub use dbcn::*;
pub use dbtr::*;
pub use fwft::*;
pub use hsm::*;
pub use mpxy::*;
pub use nacl::*;
pub use pmu::*;
pub use rfnc::*;
pub use spi::*;
pub use srst::*;
pub use sse::*;
pub use sta::*;
pub use susp::*;
pub use time::*;

/// Raw RISC-V SBI calls.
///
/// This module is not intended for direct use; it should be used by runtime libraries for custom
/// SBI extensions, to wrap SBI `ecall` instruction into Rust friendly functions.
///
/// SBI runtime users should use functions from root of this library, or functions from other SBI
/// runtime libraries.
///
/// # Safety
///
/// Every function in this module executes an `ecall`. The current hart and execution environment
/// must route that instruction to an SBI implementation supporting the selected extension and
/// function. The extension and function IDs, together with every argument, must satisfy that
/// function's SBI specification. In particular, addresses, lengths, and shared-memory buffers
/// must be valid for the requested operation and remain accessible for its duration.
///
/// The SBI handler must follow the standard calling convention: `a7` and `a6` select the extension
/// and function, `a0` through `a5` carry arguments, `a0` and `a1` receive the error and result, and
/// registers not declared as outputs are preserved as required by that convention. These wrappers
/// do not validate function-specific argument constraints or interpret the returned value beyond
/// constructing [`SbiRet`].
pub mod raw {
    use sbi_spec::binary::SbiRet;

    /// Raw SBI call with 0 parameters.
    /// # Safety
    ///
    /// The caller must satisfy the safety contract documented on this module.
    #[inline(always)]
    pub unsafe fn sbi_call_0(eid: usize, fid: usize) -> SbiRet {
        super::binary::sbi_call_0(eid, fid)
    }

    /// Raw SBI call with 1 parameter.
    /// # Safety
    ///
    /// The caller must satisfy the safety contract documented on this module.
    #[inline(always)]
    pub unsafe fn sbi_call_1(eid: usize, fid: usize, arg0: usize) -> SbiRet {
        super::binary::sbi_call_1(eid, fid, arg0)
    }

    /// Raw SBI call with 2 parameters.
    /// # Safety
    ///
    /// The caller must satisfy the safety contract documented on this module.
    #[inline(always)]
    pub unsafe fn sbi_call_2(eid: usize, fid: usize, arg0: usize, arg1: usize) -> SbiRet {
        super::binary::sbi_call_2(eid, fid, arg0, arg1)
    }

    /// Raw SBI call with 3 parameters.
    /// # Safety
    ///
    /// The caller must satisfy the safety contract documented on this module.
    #[inline(always)]
    pub unsafe fn sbi_call_3(
        eid: usize,
        fid: usize,
        arg0: usize,
        arg1: usize,
        arg2: usize,
    ) -> SbiRet {
        super::binary::sbi_call_3(eid, fid, arg0, arg1, arg2)
    }

    /// Raw SBI call with 4 parameters.
    /// # Safety
    ///
    /// The caller must satisfy the safety contract documented on this module.
    #[inline(always)]
    pub unsafe fn sbi_call_4(
        eid: usize,
        fid: usize,
        arg0: usize,
        arg1: usize,
        arg2: usize,
        arg3: usize,
    ) -> SbiRet {
        super::binary::sbi_call_4(eid, fid, arg0, arg1, arg2, arg3)
    }

    /// Raw SBI call with 5 parameters.
    /// # Safety
    ///
    /// The caller must satisfy the safety contract documented on this module.
    #[inline(always)]
    pub unsafe fn sbi_call_5(
        eid: usize,
        fid: usize,
        arg0: usize,
        arg1: usize,
        arg2: usize,
        arg3: usize,
        arg4: usize,
    ) -> SbiRet {
        super::binary::sbi_call_5(eid, fid, arg0, arg1, arg2, arg3, arg4)
    }

    /// Raw SBI call with 6 parameters.
    /// # Safety
    ///
    /// The caller must satisfy the safety contract documented on this module.
    #[inline(always)]
    pub unsafe fn sbi_call_6(
        eid: usize,
        fid: usize,
        arg0: usize,
        arg1: usize,
        arg2: usize,
        arg3: usize,
        arg4: usize,
        arg5: usize,
    ) -> SbiRet {
        super::binary::sbi_call_6(eid, fid, arg0, arg1, arg2, arg3, arg4, arg5)
    }
}
