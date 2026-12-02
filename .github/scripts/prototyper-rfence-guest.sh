#!/usr/bin/env bash
# Boot the same RV64 Prototyper payload with and without the H extension.
set -euo pipefail

repo_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$repo_dir"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$repo_dir/target"}
case "$CARGO_TARGET_DIR" in
    /*) ;;
    *) export CARGO_TARGET_DIR="$repo_dir/$CARGO_TARGET_DIR" ;;
esac
work_dir="$CARGO_TARGET_DIR/rfence-guest"
log_dir=${QEMU_LOG_DIR:-"$repo_dir/qemu-logs"}
qemu=${QEMU_RISCV64:-qemu-system-riscv64}
mkdir -p "$work_dir" "$log_dir"

rustc --edition=2024 --target riscv64imac-unknown-none-elf -C panic=abort \
    -C opt-level=2 -C code-model=medium -C link-arg=--no-relax \
    -C link-arg=-T.github/scripts/rfence-guest/payload.ld \
    .github/scripts/rfence-guest/payload.rs -o "$work_dir/payload.elf"
rust-objcopy -O binary "$work_dir/payload.elf" "$work_dir/payload.bin"
cargo prototyper build --features hypervisor payload "$work_dir/payload.bin"

bios="$CARGO_TARGET_DIR/riscv64gc-unknown-none-elf/release/rustsbi-prototyper-payload.elf"
for h in true false; do
    log_file="$log_dir/rfence-guest-h-$h.log"
    if ! timeout 30s "$qemu" -machine virt -cpu "rv64,h=$h" -m 256M -smp 2 \
        -nographic -bios "$bios" </dev/null >"$log_file" 2>&1 ||
        ! grep -Fxq "RFENCE guest (H=$h): PASS" "$log_file"; then
        printf 'RFENCE guest test failed (H=%s): %s\n' "$h" "$log_file" >&2
        tail -80 "$log_file" >&2
        exit 1
    fi
    grep -F 'RFENCE guest' "$log_file"
done
