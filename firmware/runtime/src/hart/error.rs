//! Errors returned by hart lifecycle operations.

use crate::{Error, rustsbi::SbiRet};

/// Why a hart start request failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartError {
    /// The target hart was already started.
    AlreadyStarted,
    /// The target hart was in another state that does not allow starting.
    InvalidState,
    /// The platform could not wake the target hart.
    Wakeup(Error),
}

impl From<StartError> for SbiRet {
    fn from(error: StartError) -> Self {
        match error {
            StartError::AlreadyStarted => Self::already_available(),
            StartError::InvalidState | StartError::Wakeup(_) => Self::failed(),
        }
    }
}
