//! Platform console registration and byte-oriented device access.

use alloc::boxed::Box;
use spin::{Mutex, MutexGuard, Once};

use crate::Error as RuntimeError;
use crate::rustsbi::spec::binary::Error as SbiError;

/// A non-blocking, byte-oriented console device.
///
/// Each operation transfers at most one contiguous slice.
/// `Ok(0)` means no progress.
pub trait ConsoleDevice: Send {
    /// Writes up to `src.len()` bytes, returning the number accepted.
    ///
    /// Returns [`Error::Denied`] if access is denied or [`Error::Failed`]
    /// if the device fails.
    fn write_slice(&mut self, src: &[u8]) -> Result<usize>;

    /// Reads up to `dst.len()` bytes, returning the number received.
    ///
    /// Returns [`Error::Denied`] if access is denied or [`Error::Failed`]
    /// if the device fails.
    fn read_slice(&mut self, dst: &mut [u8]) -> Result<usize>;
}

/// An error encountered when accessing or using the console.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Error {
    /// Console input or output is not permitted.
    Denied,
    /// A console read or write failed because of an I/O error.
    ///
    /// RustSBI also returns this error when the console is unavailable.
    Failed,
}

impl From<Error> for SbiError {
    fn from(error: Error) -> Self {
        match error {
            Error::Denied => Self::Denied,
            Error::Failed => Self::Failed,
        }
    }
}

/// Result of accessing or using the console.
pub type Result<T> = core::result::Result<T, Error>;

static CONSOLE: Once<Mutex<Box<dyn ConsoleDevice>>> = Once::new();

/// Registers the platform's initialized console device.
///
/// A second registration returns [`RuntimeError::AlreadyInitialized`].
pub fn init(device: Box<dyn ConsoleDevice>) -> crate::Result<()> {
    let mut initialized = false;
    CONSOLE.call_once(|| {
        initialized = true;
        Mutex::new(device)
    });
    initialized
        .then_some(())
        .ok_or(RuntimeError::AlreadyInitialized)
}

/// Locks the registered console device.
///
/// Returns [`Error::Failed`] if no console device has been registered.
pub fn get() -> Result<MutexGuard<'static, Box<dyn ConsoleDevice>>> {
    CONSOLE.get().map(Mutex::lock).ok_or(Error::Failed)
}
