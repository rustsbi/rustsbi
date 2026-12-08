//! Debug console and legacy byte I/O.
//!
//! # References
//!
//! - Specification: [RISC-V SBI v3.0, Section 12](https://docs.riscv.org/reference/sbi/_attachments/riscv-sbi.pdf#page=51) —
//!   DBCN transfers and function-specific error tables 50-52.

use alloc::boxed::Box;
use core::fmt;
use runtime::{
    Error, Result,
    memory::{PhysAddr, PhysAddrRange, SupervisorRam},
    rustsbi::{self, Physical, SbiRet},
    sync::{Once, SpinLock},
};

use crate::driver::console::ConsoleDevice;

// Bound stack use and work performed while the console device lock is held.
const MAX_TRANSFER_BYTES: usize = 256;

static CONSOLE: Once<Console> = Once::new();

/// Synchronized platform console service backing SBI DBCN and firmware logging.
pub(crate) struct Console {
    device: SpinLock<Box<dyn ConsoleDevice>>,
}

impl Console {
    /// Registers the platform console device once during coldboot.
    pub(crate) fn init(device: Box<dyn ConsoleDevice>) -> Result<&'static Self> {
        let mut initialized = false;
        let console = CONSOLE.call_once(|| {
            initialized = true;
            Self {
                device: SpinLock::new(device),
            }
        });
        initialized
            .then_some(console)
            .ok_or(Error::AlreadyAvailable)
    }

    /// Returns the registered console service, if initialized.
    pub(super) fn get() -> Option<&'static Self> {
        CONSOLE.get()
    }

    /// Performs one non-blocking write of at most `bytes.len()` bytes.
    fn write_chunk(&self, bytes: &[u8]) -> Result<usize> {
        let count = self.device.lock().write(bytes)?;
        if count > bytes.len() {
            return Err(Error::Io);
        }
        Ok(count)
    }

    /// Performs one non-blocking read of at most `bytes.len()` bytes.
    fn read_chunk(&self, bytes: &mut [u8]) -> Result<usize> {
        let count = self.device.lock().read(bytes)?;
        if count > bytes.len() {
            return Err(Error::Io);
        }
        Ok(count)
    }

    /// Writes every byte in `bytes`, spinning whenever the backend accepts zero bytes.
    fn write_all_blocking(&self, bytes: &[u8]) -> Result<()> {
        let mut written = 0;
        while written < bytes.len() {
            let count = self.write_chunk(&bytes[written..])?;
            if count == 0 {
                core::hint::spin_loop();
            } else {
                written += count;
            }
        }
        Ok(())
    }
}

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
    // This differs from Section 3.2's generic `SBI_ERR_INVALID_ADDRESS` and
    // `SBI_ERR_FAILED` guidance; this adapter follows the DBCN tables.
    #[inline]
    fn validate_buffer<P>(buffer: &Physical<P>) -> Result<Option<SupervisorRam>, SbiRet> {
        let len = buffer.num_bytes();
        if len == 0 {
            return Ok(None);
        }

        if buffer.phys_addr_hi() != 0 {
            return Err(SbiRet::invalid_param());
        }

        let range = PhysAddrRange::from_start_len(PhysAddr::new(buffer.phys_addr_lo()), len)
            .map_err(|_| SbiRet::invalid_param())?;
        let ram = SupervisorRam::validate(range).map_err(|_| SbiRet::invalid_param())?;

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

/// Prints formatted arguments to the console device, if one is present.
///
/// Used by the `print!` and `println!` macros.
/// Retries until all bytes have been written, spinning whenever a write returns zero.
/// Does nothing if no console device has been initialized.
/// Stops on backend errors without recursively logging through the failed device.
pub(crate) fn _print(args: fmt::Arguments) {
    use core::fmt::Write as _;

    struct ConsoleWriter<'a>(&'a Console);

    impl fmt::Write for ConsoleWriter<'_> {
        #[inline]
        fn write_str(&mut self, s: &str) -> fmt::Result {
            self.0
                .write_all_blocking(s.as_bytes())
                .map_err(|_| fmt::Error)
        }
    }

    let Some(console) = Console::get() else {
        return;
    };
    let _ = ConsoleWriter(console).write_fmt(args);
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
