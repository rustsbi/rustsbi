//! Platform reset-device ownership and reset requests.

use alloc::boxed::Box;
use spin::{Mutex, Once};

use crate::Error as RuntimeError;
use crate::rustsbi::spec::binary::Error as SbiError;

/// A supported system-reset type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetType {
    /// A request to power off the system.
    Shutdown,
    /// A request to perform a cold reboot.
    ColdReboot,
    /// A request to perform a warm reboot.
    WarmReboot,
    /// A vendor- or platform-specific reset type.
    VendorSpecific(u32),
}

/// The reason supplied with a system-reset request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetReason {
    /// No specific reason.
    NoReason,
    /// A system failure.
    SystemFailure,
    /// An SBI implementation-specific reason.
    SbiSpecific(u32),
    /// A vendor- or platform-specific reason.
    VendorSpecific(u32),
}

/// A validated system-reset request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetRequest {
    reset_type: ResetType,
    reset_reason: ResetReason,
}

impl ResetRequest {
    /// Creates a request from a reset type and reason.
    pub const fn new(reset_type: ResetType, reset_reason: ResetReason) -> Self {
        Self {
            reset_type,
            reset_reason,
        }
    }

    /// Returns the requested reset type.
    pub const fn reset_type(self) -> ResetType {
        self.reset_type
    }

    /// Returns the supplied reset reason.
    pub const fn reset_reason(self) -> ResetReason {
        self.reset_reason
    }
}

/// An error returned by a platform reset device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// This device does not implement the requested reset type or reason.
    InvalidParam,
    /// The platform lacks a dependency required for the requested reset.
    NotSupported,
    /// The reset operation failed.
    Failed,
}

impl From<Error> for SbiError {
    fn from(error: Error) -> Self {
        match error {
            Error::InvalidParam => Self::InvalidParam,
            Error::NotSupported => Self::NotSupported,
            Error::Failed => Self::Failed,
        }
    }
}

/// Result of a platform reset operation.
pub type Result<T> = core::result::Result<T, Error>;

/// A platform system-reset device.
pub trait ResetDevice: Send {
    /// Attempts the requested reset.
    ///
    /// A successful reset does not return, so `Ok` is uninhabited.
    fn system_reset(&mut self, request: ResetRequest) -> Result<!>;
}

/// The registered reset device, shared by all harts.
pub struct Reset {
    device: Mutex<Box<dyn ResetDevice>>,
}

impl Reset {
    /// Attempts a reset while excluding concurrent reset requests.
    ///
    /// A successful reset does not return, so `Ok` is uninhabited.
    pub fn reset(&self, request: ResetRequest) -> Result<!> {
        self.device.lock().system_reset(request)
    }
}

static RESET: Once<Reset> = Once::new();

/// Registers an initialized reset device and takes ownership of it.
///
/// A second registration returns [`RuntimeError::AlreadyInitialized`].
pub fn init(device: impl ResetDevice + 'static) -> crate::Result<()> {
    let mut initialized = false;
    RESET.call_once(|| {
        initialized = true;
        Reset {
            device: Mutex::new(Box::new(device)),
        }
    });
    initialized
        .then_some(())
        .ok_or(RuntimeError::AlreadyInitialized)
}

/// Returns the registered reset device, if present.
pub fn get() -> Option<&'static Reset> {
    RESET.get()
}
