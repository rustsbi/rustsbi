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
    fn map_error(error: Error) -> SbiRet {
        match error {
            Error::Denied => SbiRet::denied(),
            _ => SbiRet::failed(),
        }
    }

    // Console transfers require the complete buffer to belong to registered
    // supervisor memory; a zero-length transfer does not inspect its address.
    // SBI v3.0 DBCN tables 50–51 assign `SBI_ERR_INVALID_PARAM` to buffers
    // that do not satisfy Section 3.2.
    #[inline]
    fn validate_buffer<P>(buffer: &Physical<P>) -> Result<Option<SupervisorRam>, SbiRet> {
        let len = buffer.num_bytes();
        if len == 0 {
            return Ok(None);
        }
        let ram = shmem::validate_ram(buffer.phys_addr_lo(), buffer.phys_addr_hi(), len)
            .map_err(|_| SbiRet::invalid_param())?;
        Ok(Some(ram))
    }
}

impl rustsbi::Console for SbiConsole {
    /// Writes bytes from the physical buffer described by `buffer`.
    #[inline]
    fn write(&self, buffer: Physical<&[u8]>) -> SbiRet {
        let ram = match Self::validate_buffer(&buffer) {
            Ok(Some(ram)) => ram,
            Ok(None) => return SbiRet::success(0),
            Err(error) => return error,
        };

        // One ecall performs at most one bounded-size device operation and
        // reports any unconsumed suffix to the supervisor.
        let mut chunk = [0; MAX_TRANSFER_BYTES];
        let chunk_len = ram.range().size().min(chunk.len());
        if ram.read_bytes(0, &mut chunk[..chunk_len]).is_err() {
            return SbiRet::invalid_param();
        }
        match self.console.write_chunk(&chunk[..chunk_len]) {
            Ok(count) => SbiRet::success(count),
            Err(error) => Self::map_error(error),
        }
    }

    /// Reads bytes into the physical buffer described by `buffer`.
    #[inline]
    fn read(&self, buffer: Physical<&mut [u8]>) -> SbiRet {
        let ram = match Self::validate_buffer(&buffer) {
            Ok(Some(ram)) => ram,
            Ok(None) => return SbiRet::success(0),
            Err(error) => return error,
        };

        let mut chunk = [0; MAX_TRANSFER_BYTES];
        let chunk_len = ram.range().size().min(chunk.len());
        let count = match self.console.read_chunk(&mut chunk[..chunk_len]) {
            Ok(count) => count,
            Err(error) => return Self::map_error(error),
        };
        if count != 0 && ram.write_bytes(0, &chunk[..count]).is_err() {
            return SbiRet::invalid_param();
        }
        SbiRet::success(count)
    }

    /// Writes `byte` to the console, blocking until accepted.
    #[inline]
    fn write_byte(&self, byte: u8) -> SbiRet {
        match self.console.write_all_blocking(&[byte]) {
            Ok(()) => SbiRet::success(0),
            Err(error) => Self::map_error(error),
        }
    }
}
