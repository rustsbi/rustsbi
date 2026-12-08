use core::str::FromStr;
use log::{Level, LevelFilter};
use runtime::{Error, Result, sync::SpinLock};

use crate::println;

/// Synchronized logger implementation for RustSBI with ANSI colored output.
pub(crate) struct Logger {
    lock: SpinLock<()>,
}

static LOGGER: Logger = Logger {
    lock: SpinLock::new(()),
};

impl Logger {
    /// Initializes the global logger using `config::LOG_LEVEL`, defaulting to `Info`.
    pub(crate) fn init() -> Result<()> {
        let max_level =
            LevelFilter::from_str(crate::config::LOG_LEVEL).unwrap_or(LevelFilter::Info);

        log::set_max_level(max_level);
        log::set_logger(&LOGGER).map_err(|_| Error::AlreadyAvailable)
    }
}

impl log::Log for Logger {
    #[inline]
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }

    #[inline]
    fn log(&self, record: &log::Record) {
        let _guard = self.lock.lock();

        const ERROR_COLOR: u8 = 31; // Red
        const WARN_COLOR: u8 = 93; // Bright yellow
        const INFO_COLOR: u8 = 32; // Green
        const DEBUG_COLOR: u8 = 36; // Cyan
        const TRACE_COLOR: u8 = 90; // Bright black

        let color_code = match record.level() {
            Level::Error => ERROR_COLOR,
            Level::Warn => WARN_COLOR,
            Level::Info => INFO_COLOR,
            Level::Debug => DEBUG_COLOR,
            Level::Trace => TRACE_COLOR,
        };

        println!(
            "\x1b[1;37m[RustSBI] \x1b[1;{color_code}m{:^5}\x1b[0m - {}",
            record.level(),
            record.args(),
        );
    }

    #[inline]
    fn flush(&self) {}
}
