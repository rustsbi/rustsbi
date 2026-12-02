//! SBI Debug Console (DBCN) adapter over the platform console service.
//!
//! # References
//!
//! - Specification: [RISC-V SBI v3.0, Section 12](https://docs.riscv.org/reference/sbi/_attachments/riscv-sbi.pdf#page=51) —
//!   DBCN transfers and function-specific error tables 50-52.

use runtime::{
    Error,
    memory::SupervisorRam,
    rustsbi::{self, Physical, SbiRet},
};
use sbi_spec::binary::Error as SbiError;

use super::shmem;
use crate::console::Console;

// Bound stack use and work performed while the console device lock is held.
const MAX_TRANSFER_BYTES: usize = 256;

/// SBI console service over a registered [`Console`].
pub(super) struct SbiConsole {
    console: &'static Console,
}

impl SbiConsole {
    pub(super) const fn new(console: &'static Console) -> Self {
        Self { console }
    }

    /// Maps device errors to the errors supported by SBI DBCN.
    #[inline]
    fn map_error(error: Error) -> SbiError {
        match error {
            Error::Denied => SbiError::Denied,
            _ => SbiError::Failed,
        }
    }

    // Console transfers require the complete buffer to belong to registered
    // supervisor memory; a zero-length transfer does not inspect its address.
    // SBI v3.0 DBCN tables 50–51 assign `SBI_ERR_INVALID_PARAM` to buffers
    // that do not satisfy Section 3.2.
    #[inline]
    fn validate_buffer<P>(buffer: &Physical<P>) -> Result<SupervisorRam, SbiRet> {
        let len = buffer.num_bytes();
        if len == 0 {
            // `?` returns the complete SBI response to the caller.
            return Err(SbiRet::success(0));
        }
        shmem::validate_ram(buffer.phys_addr_lo(), buffer.phys_addr_hi(), len)
            .map_err(|_| SbiRet::invalid_param())
    }
}

impl rustsbi::Console for SbiConsole {
    /// Writes bytes from the physical buffer described by `buffer`.
    #[inline]
    fn write(&self, buffer: Physical<&[u8]>) -> SbiRet {
        let ram = Self::validate_buffer(&buffer)?;

        // One ecall performs at most one bounded-size device operation and
        // reports any unconsumed suffix to the supervisor.
        let chunk = &mut [0; MAX_TRANSFER_BYTES][..ram.range().size().min(MAX_TRANSFER_BYTES)];
        ram.read_bytes(0, chunk)
            .map_err(|_| SbiError::InvalidParam)?;
        let count = self.console.write_chunk(chunk).map_err(Self::map_error)?;
        SbiRet::success(count)
    }

    /// Reads bytes into the physical buffer described by `buffer`.
    #[inline]
    fn read(&self, buffer: Physical<&mut [u8]>) -> SbiRet {
        let ram = Self::validate_buffer(&buffer)?;
        let chunk = &mut [0; MAX_TRANSFER_BYTES][..ram.range().size().min(MAX_TRANSFER_BYTES)];
        let count = self.console.read_chunk(chunk).map_err(Self::map_error)?;
        ram.write_bytes(0, &chunk[..count])
            .map_err(|_| SbiError::InvalidParam)?;
        SbiRet::success(count)
    }

    /// Writes `byte` to the console, blocking until accepted.
    #[inline]
    fn write_byte(&self, byte: u8) -> SbiRet {
        self.console
            .write_all_blocking(&[byte])
            .map_err(Self::map_error)?;
        SbiRet::success(0)
    }
}
