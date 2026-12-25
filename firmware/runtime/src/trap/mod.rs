//! Machine trap entry, dispatch, instruction emulation, and S/HS/VS forwarding.

use core::sync::atomic::{AtomicBool, Ordering};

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
static OBSERVE_SBI_CALLS: AtomicBool = AtomicBool::new(false);

/// Registers a single observer invoked on lower-mode synchronous exceptions
/// handled or forwarded by Runtime (used for SBI PMU firmware event counters).
pub fn set_exception_observer(observer: fn(Exception)) -> Result<()> {
    EXCEPTION_OBSERVER.try_init_with(|| {
        OBSERVE_SBI_CALLS.store(true, Ordering::Relaxed);
        Ok(observer)
    })?;
    Ok(())
}

/// Same slot as [`set_exception_observer`], excluding SBI calls handled by Runtime.
pub fn set_exception_observer_without_sbi_calls(observer: fn(Exception)) -> Result<()> {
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
