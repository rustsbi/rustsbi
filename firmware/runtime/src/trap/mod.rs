//! Machine trap entry, dispatch, instruction emulation, and S/HS/VS forwarding.

use csr::{
    Read,
    standard::isa::privileged::machine::{Mcause, Mepc, Mtval},
};
use riscv_csr_spec::standard::isa::values::{
    address::Address,
    trap::{CauseValue, Exception, TrapValueBits},
};

use crate::{Error as RuntimeError, Result, sync::Once};

mod decode;
mod dispatch;
mod ecall;
mod emulate;
pub(crate) mod entry;
mod ex_table;
mod frame;
mod memory;
mod redirect;
mod sse;
mod vector;

pub use riscv_csr_spec::standard::isa::values::trap::Exception as TrapException;

#[cfg(target_arch = "riscv64")]
pub(crate) use vector::install_erratum_vector;
pub(crate) use vector::{delegate_supervisor_traps, install_for_startup};

static EXCEPTION_OBSERVER: Once<fn(Exception)> = Once::new();

/// Registers a single observer for lower-mode synchronous exceptions before
/// Runtime attempts emulation or forwarding.
///
/// Supervisor ecalls dispatched as SBI calls bypass the observer.
pub fn set_exception_observer(observer: fn(Exception)) -> Result<()> {
    EXCEPTION_OBSERVER.init(observer).map(|_| ())
}

#[inline]
pub(super) fn observe_exception(exception: Exception) {
    if let Some(&observer) = EXCEPTION_OBSERVER.get() {
        observer(exception);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Fault {
    cause: Exception,
    address: Address,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Error {
    Unsupported,
    Fault(Fault),
    Runtime(RuntimeError),
}

/// Raw machine-trap CSR state read on the current hart for fatal diagnostics.
#[derive(Clone, Copy, Debug)]
pub struct FaultSnapshot {
    /// Interrupt flag and cause code from `mcause`.
    pub mcause: CauseValue,
    /// Interrupted program counter from `mepc`.
    pub mepc: Address,
    /// Additional exception information from `mtval`, interpreted according to `mcause`.
    pub mtval: TrapValueBits,
}

impl FaultSnapshot {
    /// Reads `mcause`, `mepc`, and `mtval` from the current hart.
    #[inline]
    pub fn capture() -> Self {
        Self {
            mcause: Mcause::read(),
            mepc: Mepc::read(),
            mtval: Mtval::read(),
        }
    }
}
