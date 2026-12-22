//! Integration tests driving the compiled xtask binary.

use std::{
    fs,
    path::{Path, PathBuf},
};

use assert_cmd::Command;
use tempfile::TempDir;

fn xtask() -> Command {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
}

/// Both riscv targets the prototyper pipeline needs.
fn riscv_targets_installed() -> bool {
    let installed = std::process::Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default();
    installed.contains("riscv64gc-unknown-none-elf")
        && installed.contains("riscv64imac-unknown-none-elf")
}

fn boot_stack_size(firmware: &Path) -> usize {
    let output = std::process::Command::new("rust-nm")
        .arg("--print-size")
        .arg(firmware)
        .output()
        .expect("rust-nm is required to inspect the firmware ELF");
    assert!(output.status.success(), "rust-nm failed: {output:?}");
    let symbols = String::from_utf8(output.stdout).unwrap();
    let stack = symbols
        .lines()
        .find(|line| {
            line.split_whitespace()
                .last()
                .is_some_and(|name| name.ends_with("BOOT_STACK"))
        })
        .expect("firmware ELF has no BOOT_STACK symbol");
    usize::from_str_radix(stack.split_whitespace().nth(1).unwrap(), 16).unwrap()
}

#[test]
fn configured_boot_topology_builds_and_rejects_invalid_bounds() {
    if !riscv_targets_installed() {
        eprintln!("skipping: riscv targets not installed");
        return;
    }
    let target_dir = TempDir::new().unwrap();
    let yuzuki_neko = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../firmware/prototyper/config/yuzuki-neko.toml");
    xtask()
        .args(["prototyper", "build", "--debug", "--config-file"])
        .arg(yuzuki_neko)
        .env("CARGO_TARGET_DIR", target_dir.path())
        .assert()
        .success();
    let single_hart_elf = target_dir
        .path()
        .join("riscv64gc-unknown-none-elf/debug/rustsbi-prototyper-dynamic.elf");
    assert_eq!(boot_stack_size(&single_hart_elf), 16 * 1024);
    assert!(
        target_dir
            .path()
            .join("prototyper/generated_config.rs")
            .exists()
    );

    xtask()
        .args(["prototyper", "test", "--no-run", "--debug"])
        .env("CARGO_TARGET_DIR", target_dir.path())
        .assert()
        .success();
    let firmware: PathBuf = target_dir
        .path()
        .join("riscv64gc-unknown-none-elf/debug/rustsbi-prototyper-payload-test.bin");
    // After switching from dynamic to payload mode, check the actual image
    // at the default payload offset (0x80200000 - 0x80000000).
    let image = fs::read(&firmware).unwrap();
    let payload = fs::read(target_dir.path().join("mbench/test-0x80200000/mbench.bin")).unwrap();
    assert!(!payload.is_empty());
    assert!(image[0x20_0000..].starts_with(&payload));
    let default_elf = target_dir
        .path()
        .join("riscv64gc-unknown-none-elf/debug/rustsbi-prototyper-payload-test.elf");
    assert_eq!(boot_stack_size(&default_elf), 32 * 1024);

    // An ELF-size check cannot catch debug discovery overflowing this stack.
    if std::process::Command::new("qemu-system-riscv64")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        xtask()
            .args([
                "prototyper",
                "test",
                "--debug",
                "--smp",
                "4",
                "--timeout",
                "30",
                "--retries",
                "1",
            ])
            .env("CARGO_TARGET_DIR", target_dir.path())
            .assert()
            .success();
    } else {
        eprintln!("skipping debug boot: qemu-system-riscv64 not installed");
    }

    let default_config = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../firmware/prototyper/config/default.toml"),
    )
    .unwrap();
    let small_stack_config = target_dir.path().join("small-stack.toml");
    fs::write(
        &small_stack_config,
        format!("num_hart_max = 1\nstack_size_per_hart = 8192\n{default_config}"),
    )
    .unwrap();
    xtask()
        .args(["prototyper", "build", "--debug", "--config-file"])
        .arg(&small_stack_config)
        .env("CARGO_TARGET_DIR", target_dir.path())
        .assert()
        .success();
    assert_eq!(boot_stack_size(&single_hart_elf), 8192);

    let larger_topology_config = target_dir.path().join("larger-topology.toml");
    fs::write(
        &larger_topology_config,
        format!("num_hart_max = 16\n{default_config}"),
    )
    .unwrap();
    xtask()
        .args(["prototyper", "build", "--debug", "--config-file"])
        .arg(&larger_topology_config)
        .env("CARGO_TARGET_DIR", target_dir.path())
        .assert()
        .success();
    assert_eq!(boot_stack_size(&single_hart_elf), 32 * 1024);

    let invalid_config = target_dir.path().join("invalid.toml");
    for (key, value, error) in [
        (
            "stack_size_per_hart",
            128,
            "stack size must exceed the trap frame",
        ),
        (
            "stack_size_per_hart",
            8193,
            "stack size must be a multiple of the stack alignment",
        ),
    ] {
        fs::write(
            &invalid_config,
            format!("{key} = {value}\n{default_config}"),
        )
        .unwrap();
        let result = xtask()
            .args(["prototyper", "build", "--debug", "--config-file"])
            .arg(&invalid_config)
            .env("CARGO_TARGET_DIR", target_dir.path())
            .assert()
            .failure();
        assert!(
            String::from_utf8_lossy(&result.get_output().stderr).contains(error),
            "expected {error:?} in stderr: {}",
            String::from_utf8_lossy(&result.get_output().stderr)
        );
    }
}

#[test]
fn busy_target_dir_rejects_commands_before_overwriting_inputs() {
    let target = TempDir::new().unwrap();
    let inputs = target.path().join("prototyper");
    fs::create_dir(&inputs).unwrap();
    let config = inputs.join("config.toml");
    fs::write(&config, "in use").unwrap();
    fs::write(target.path().join("kernel.bin"), b"payload").unwrap();
    let guard = fs::File::create(target.path().join(".prototyper.lock")).unwrap();
    guard.lock().unwrap();

    for args in [
        &["build", "dynamic"][..],
        &["build", "payload", "kernel.bin"],
        &["build", "--debug", "jump"],
        &["build", "--target", "riscv64imac-unknown-none-elf"],
        &["test", "--no-run"],
        &["bench", "--no-run"],
    ] {
        let result = xtask()
            .current_dir(target.path())
            .arg("prototyper")
            .args(args)
            .env("CARGO_TARGET_DIR", target.path())
            .timeout(std::time::Duration::from_secs(10))
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(stderr.contains("another Prototyper command"), "{stderr}");
        assert!(stderr.contains("CARGO_TARGET_DIR"), "{stderr}");
        assert_eq!(fs::read_to_string(&config).unwrap(), "in use");
    }
}

#[test]
fn failed_generation_releases_the_target_dir_lock() {
    let target = TempDir::new().unwrap();
    let inputs = target.path().join("prototyper");
    // Fail after copying config.toml, before invoking the cross compiler.
    fs::create_dir_all(inputs.join("generated_config.rs")).unwrap();
    for mode in ["dynamic", "jump"] {
        let result = xtask()
            .args(["prototyper", "build", mode])
            .env("CARGO_TARGET_DIR", target.path())
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(
            stderr.contains("failed to write generated file"),
            "{stderr}"
        );
    }
}
