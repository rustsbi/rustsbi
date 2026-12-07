//! Debug console and legacy byte I/O.
//!
//! # References
//!
//! - Specification: [RISC-V SBI v3.0, Section 12](https://docs.riscv.org/reference/sbi/_attachments/riscv-sbi.pdf#page=51) —
//!   DBCN transfers and function-specific error tables 50-52.

#![forbid(unsafe_code)]

use core::fmt;
use runtime::{
    Error, Result, console,
    memory::{PhysAddr, PhysAddrRange, SupervisorMemory},
    rustsbi::{Console as SbiConsoleDevice, Physical, SbiRet},
};
use sbi_spec::binary::Error as SbiError;

/// Maximum number of bytes per console operation.
///
/// This limit is specific to the RustSBI firmware and prevents the execution path
/// from being blocked for too long.
///
/// If S-mode software needs to transfer more bytes, it should preferably use the
/// S-mode kernel's asynchronous console driver; repeated transfers through SBI
/// should be the secondary option.
const MAX_TRANSFER_BYTES: usize = 256;

/// SBI console service over a platform console device.
pub(crate) struct SbiConsole {
    supervisor_memory: &'static SupervisorMemory,
}

impl SbiConsole {
    /// Creates an SBI debug console service that validates non-empty read and
    /// write buffers against the given supervisor memory.
    ///
    /// # Runtime console
    ///
    /// During firmware initialization, the firmware creates this service only
    /// if the platform has registered a console device with the RustSBI runtime.
    /// The service looks up that device when it performs actual console I/O.
    #[inline]
    pub(crate) fn new(supervisor_memory: &'static SupervisorMemory) -> Self {
        Self { supervisor_memory }
    }

    /// Write a byte into the global console in the RustSBI runtime.
    pub(super) fn write_byte_blocking(&self, byte: u8) -> Result<()> {
        loop {
            let written = console::get()
                .ok_or(Error::NotReady)?
                .write_slice(&[byte])?;
            match written {
                0 => core::hint::spin_loop(),
                1 => return Ok(()),
                _ => return Err(Error::IoError),
            }
        }
    }
}

impl SbiConsoleDevice for SbiConsole {
    /// Writes bytes from the physical buffer described by `buffer`.
    #[inline]
    fn write(&self, buffer: Physical<&[u8]>) -> SbiRet {
        let start = validate_dbcn_buffer(self.supervisor_memory, &buffer)?;

        // In RustSBI, one ecall performs at most one bounded-size device operation and
        // reports possible partial success to the supervisor.
        let chunk = &mut [0; MAX_TRANSFER_BYTES][..buffer.num_bytes().min(MAX_TRANSFER_BYTES)];
        // DBCN keeps the input buffer stable for this synchronous transfer.
        self.supervisor_memory
            .read(start, chunk)
            .map_err(memory_error)?;
        let written_count = console::get()
            .ok_or(SbiError::Failed)?
            .write_slice(chunk)
            .map_err(console_error)?;
        if written_count > chunk.len() {
            return SbiRet::failed();
        }
        SbiRet::success(written_count)
    }

    /// Reads bytes into the physical buffer described by `buffer`.
    #[inline]
    fn read(&self, buffer: Physical<&mut [u8]>) -> SbiRet {
        let start = validate_dbcn_buffer(self.supervisor_memory, &buffer)?;

        // In RustSBI, one ecall performs at most one bounded-size device operation and
        // reports possible partial success to the supervisor.
        let chunk = &mut [0; MAX_TRANSFER_BYTES][..buffer.num_bytes().min(MAX_TRANSFER_BYTES)];
        let read_count = console::get()
            .ok_or(SbiError::Failed)?
            .read_slice(chunk)
            .map_err(console_error)?;
        if read_count > chunk.len() {
            return SbiRet::failed();
        }

        // DBCN reserves the output buffer for this synchronous transfer.
        // Copy only the bytes read from the console to supervisor memory.
        self.supervisor_memory
            .write(start, &chunk[..read_count])
            .map_err(memory_error)?;
        SbiRet::success(read_count)
    }

    /// Writes `byte` to the console.
    #[inline]
    fn write_byte(&self, byte: u8) -> SbiRet {
        self.write_byte_blocking(byte).map_err(console_error)?;
        SbiRet::success(0)
    }
}

/// Prints formatted arguments to the console device, if one is present.
///
/// This in an internal function used by the `print!` and `println!` macros,
/// dedicated for the firmware itself to write to the console.
/// S-mode console requests are instead processed by separate SBI console handlers.
///
/// This continues writing until all output is written or an error occurs,
/// but possible errors are silently dropped.
#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    use core::fmt::Write as _;

    struct ConsoleWriter;

    impl fmt::Write for ConsoleWriter {
        #[inline]
        fn write_str(&mut self, s: &str) -> fmt::Result {
            let bytes = s.as_bytes();
            let mut written = 0;
            while written < bytes.len() {
                let n = console::get()
                    .ok_or(fmt::Error)?
                    .write_slice(&bytes[written..])
                    .map_err(|_| fmt::Error)?;
                if n > bytes.len() - written {
                    return Err(fmt::Error);
                }
                if n == 0 {
                    core::hint::spin_loop();
                } else {
                    written += n;
                }
            }
            Ok(())
        }
    }

    if console::get().is_none() {
        return;
    }
    let _ = ConsoleWriter.write_fmt(args);
}

#[macro_export]
#[allow(unused)]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::sbi::console::_print(core::format_args!($($arg)*))
    }
}

#[macro_export]
#[allow(unused)]
macro_rules! println {
    () => ($crate::print!("\r\n"));
    ($($arg:tt)*) => {{
        $crate::sbi::console::_print(core::format_args!($($arg)*));
        $crate::sbi::console::_print(core::format_args!("\r\n"));
    }}
}

/// Validates the physical buffer for an SBI DBCN transfer.
///
/// The shared-memory access check is defined in section 3.2, the RISC-V SBI standard v3.0:
///
/// > ... MUST check that the supervisor-mode software is allowed to access the
/// > specified physical memory range with the access type requested (read and/or write).
///
/// Returns the physical base address of a valid non-empty buffer.
///
/// This function does not check for read or write memory permission.
///
/// # Errors
///
/// Returns the SBI response for an empty or invalid buffer in `Err`.
/// An empty buffer returns `SBI_SUCCESS` with a value of zero.
/// An invalid buffer returns `SBI_ERR_INVALID_PARAM`.
#[inline(always)]
fn validate_dbcn_buffer<P>(
    supervisor_memory: &SupervisorMemory,
    buffer: &Physical<P>,
) -> Result<PhysAddr, SbiRet> {
    let len = buffer.num_bytes();
    if len == 0 {
        return Err(SbiRet::success(0));
    }

    // SBI passes the base address in two XLEN-wide halves.
    // The RustSBI firmware supports base addresses that fit in XLEN bits.
    // Future RustSBI firmware versions may lift this limit.
    if buffer.phys_addr_hi() != 0 {
        return Err(SbiRet::invalid_param());
    }
    let start = PhysAddr::new(buffer.phys_addr_lo());

    // The entire buffer must fit within a registered supervisor memory region.
    let range = PhysAddrRange::from_start_len(start, len).map_err(memory_error)?;
    supervisor_memory.check_range(range).map_err(memory_error)?;
    Ok(start)
}

/// Maps RustSBI specific device errors to the standard SBI DBCN errors.
#[inline]
fn console_error(error: Error) -> SbiError {
    match error {
        Error::AccessDenied => SbiError::Denied,
        _ => SbiError::Failed,
    }
}

/// Returns SbiError::InvalidParam on supervisor memory error.
#[inline]
fn memory_error(_: Error) -> SbiError {
    SbiError::InvalidParam
}
