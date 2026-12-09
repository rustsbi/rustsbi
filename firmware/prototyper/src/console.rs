//! Synchronized platform console service backing firmware logging, panics, and SBI DBCN.

use alloc::boxed::Box;
use core::fmt;
use runtime::{
    Error, Result,
    boot::DeviceTreeView,
    sync::{Once, SpinLock},
};

use crate::driver::console::{self as driver, ConsoleDevice};

static CONSOLE: Once<Console> = Once::new();

/// Discovers and publishes the platform console device once during coldboot.
pub(crate) fn init(fdt: &DeviceTreeView<'_>) -> Result<()> {
    let Some(device) = driver::init(fdt)? else {
        return Ok(());
    };
    CONSOLE.init(Console {
        device: SpinLock::new(device),
    })?;
    Ok(())
}

/// Returns the registered console service, if initialized.
pub(crate) fn get() -> Option<&'static Console> {
    CONSOLE.get()
}

/// Writes one formatted CRLF-terminated line to the console, if initialized.
pub(crate) fn write_line(args: fmt::Arguments<'_>) {
    let Some(console) = get() else {
        return;
    };
    let mut device = console.device.lock();
    write_line_locked(device.as_mut(), args);
}

/// Attempts to write one formatted CRLF-terminated line without blocking on the console lock.
pub(crate) fn try_write_line(args: fmt::Arguments<'_>) {
    let Some(console) = get() else {
        return;
    };
    let Some(mut device) = console.device.try_lock() else {
        return;
    };
    write_line_locked(device.as_mut(), args);
}

/// Synchronized platform console service shared by firmware logging and SBI DBCN.
pub(crate) struct Console {
    device: SpinLock<Box<dyn ConsoleDevice>>,
}

impl Console {
    /// Performs one non-blocking write of at most `bytes.len()` bytes.
    pub(crate) fn write_chunk(&self, bytes: &[u8]) -> Result<usize> {
        let count = self.device.lock().write(bytes)?;
        if count > bytes.len() {
            return Err(Error::Io);
        }
        Ok(count)
    }

    /// Performs one non-blocking read of at most `bytes.len()` bytes.
    pub(crate) fn read_chunk(&self, bytes: &mut [u8]) -> Result<usize> {
        let count = self.device.lock().read(bytes)?;
        if count > bytes.len() {
            return Err(Error::Io);
        }
        Ok(count)
    }

    /// Writes every byte in `bytes`, spinning whenever the backend accepts zero bytes.
    pub(crate) fn write_all_blocking(&self, bytes: &[u8]) -> Result<()> {
        let mut device = self.device.lock();
        write_all_locked(device.as_mut(), bytes)
    }
}

fn write_line_locked(device: &mut dyn ConsoleDevice, args: fmt::Arguments<'_>) {
    use core::fmt::Write as _;

    struct LockedWriter<'a>(&'a mut dyn ConsoleDevice);

    impl fmt::Write for LockedWriter<'_> {
        #[inline]
        fn write_str(&mut self, s: &str) -> fmt::Result {
            write_all_locked(self.0, s.as_bytes()).map_err(|_| fmt::Error)
        }
    }

    let mut writer = LockedWriter(device);
    if writer.write_fmt(args).is_ok() {
        let _ = writer.write_str("\r\n");
    }
}

fn write_all_locked(device: &mut dyn ConsoleDevice, bytes: &[u8]) -> Result<()> {
    let mut written = 0;
    while written < bytes.len() {
        let count = device.write(&bytes[written..])?;
        if count > bytes.len() - written {
            return Err(Error::Io);
        }
        if count == 0 {
            core::hint::spin_loop();
        } else {
            written += count;
        }
    }
    Ok(())
}
