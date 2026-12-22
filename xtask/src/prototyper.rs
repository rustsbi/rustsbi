mod build;
mod config;
mod generate;
mod kernels;
mod qemu;
mod target;

#[cfg(test)]
mod tests;

use std::fs::{self, File, TryLockError};

use anyhow::{Context, Result, bail};
use clap::Subcommand;

use crate::utils::cargo_target_dir;

pub(crate) const PACKAGE_NAME: &str = "rustsbi-prototyper";

/// Prototyper commands. `build` produces firmware; `test` and `bench`
/// build `firmware/mbench` with config-derived addresses, run it in QEMU,
/// and verify the capture with `mbench` (unless `--no-run`).
#[derive(Debug, Subcommand, Clone)]
pub enum PrototyperCommand {
    /// Build RustSBI Prototyper firmware.
    Build(build::BuildArgs),
    /// Build `mbench` in check mode with Prototyper, run it in QEMU, and verify compliance.
    Test(kernels::KernelArgs),
    /// Build `mbench` in bench mode with Prototyper, run it in QEMU, and verify benchmarks.
    Bench(kernels::KernelArgs),
}

#[cfg(test)]
pub(crate) use build::{BuildArgs, BuildMode};
pub(crate) use target::Target;

// All targets and profiles share the generated files in target/prototyper.
// Keep the lock file in place: unlinking it could let a new process lock a
// different file while another process still holds the original one.
fn lock_target_dir() -> Result<File> {
    let dir = cargo_target_dir();
    fs::create_dir_all(&dir)
        .with_context(|| format!("failed to create target directory '{}'", dir.display()))?;
    let path = dir.join(".prototyper.lock");
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("failed to open '{}'", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!(
            "another Prototyper command is using '{}'; retry or set a different CARGO_TARGET_DIR",
            dir.display()
        ),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("failed to lock '{}'", path.display()))
        }
    }
}

pub fn run(command: &PrototyperCommand) -> Result<()> {
    // Cargo's lock covers neither input generation nor subsequent objcopy,
    // packaging and QEMU runs. Acquire once, even if --pack builds twice.
    let _guard = lock_target_dir()?;
    match command {
        PrototyperCommand::Build(build_args) => {
            let status = build::run(build_args)?;
            if status.success() {
                Ok(())
            } else {
                bail!("prototyper build exited with status {status}")
            }
        }
        PrototyperCommand::Test(args) => kernels::run(kernels::Kernel::Test, args),
        PrototyperCommand::Bench(args) => kernels::run(kernels::Kernel::Bench, args),
    }
}

#[cfg(test)]
pub(crate) use config::{FirmwareLayout, resolve_in};
#[cfg(test)]
pub(crate) use generate::{BuildPaths, generate_build_inputs, render_linker_script};
