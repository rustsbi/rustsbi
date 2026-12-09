//! Per-hart FDT-declared ISA extensions and timebase frequency.

use core::ffi::CStr;
use runtime::{
    Error, Result,
    boot::{DeviceTreeView, FdtNode},
    hart::{HartId, IsaExtensions, PerHart},
    sync::Once,
};

use crate::devicetree::{for_each_cpu, u32_property};

struct HartInfo {
    extensions: PerHart<IsaExtensions>,
    timebase_frequency_hz: Option<u32>,
}

static HARTS: Once<HartInfo> = Once::new();

/// Parses `/cpus` and publishes per-hart ISA extensions and timebase frequency once.
pub(crate) fn init(fdt: &DeviceTreeView<'_>) -> Result<()> {
    let cpus = fdt.find_enabled_node("/cpus").ok_or(Error::InvalidParam)?;
    let timebase_frequency_hz =
        u32_property(cpus, "timebase-frequency").filter(|frequency| *frequency != 0);

    let mut extensions = PerHart::new(|_| IsaExtensions::empty());
    for_each_cpu(fdt, |cpu, raw_hart_id| {
        if !DeviceTreeView::node_is_enabled(cpu) {
            return Ok(());
        }
        let hart = HartId::from_raw(raw_hart_id)?;
        *extensions.get_mut(hart) = parse_cpu_extensions(cpu);
        Ok(())
    })?;

    HARTS.init(HartInfo {
        extensions,
        timebase_frequency_hz,
    })?;
    Ok(())
}

/// Returns the platform timebase frequency in Hz, if declared in `/cpus`.
pub(crate) fn timebase_frequency_hz() -> Option<u32> {
    HARTS.get().and_then(|info| info.timebase_frequency_hz)
}

/// Returns the hart's FDT-declared ISA extensions after coldboot setup.
pub(crate) fn extensions(hart: HartId) -> IsaExtensions {
    *HARTS
        .get()
        .expect("BUG: hart ISA extensions used before platform setup")
        .extensions
        .get(hart)
}

/// Returns the minimum instruction alignment in bytes for `hart`.
pub(crate) fn instruction_alignment(hart: HartId) -> usize {
    if cfg!(target_feature = "c") || extensions(hart).supports_compressed() {
        2
    } else {
        4
    }
}

fn parse_cpu_extensions(cpu: FdtNode<'_, '_>) -> IsaExtensions {
    let mut extensions = IsaExtensions::empty();

    if let Some(property) = cpu.property("riscv,isa-extensions") {
        read_extension_list(&mut extensions, property.value);
    } else if let Some(legacy_isa) = cpu
        .property("riscv,isa")
        .and_then(|property| property.as_str())
    {
        read_legacy_isa(&mut extensions, legacy_isa);
    }

    extensions
}

fn read_extension_list(extensions: &mut IsaExtensions, mut bytes: &[u8]) {
    while let Ok(extension) = CStr::from_bytes_until_nul(bytes) {
        let Ok(name) = extension.to_str() else {
            break;
        };
        insert_extension(extensions, name);
        bytes = &bytes[extension.to_bytes_with_nul().len()..];
    }
}

fn read_legacy_isa(extensions: &mut IsaExtensions, isa: &str) {
    let Some(body) = isa
        .strip_prefix("rv32")
        .or_else(|| isa.strip_prefix("rv64"))
    else {
        return;
    };

    for component in body.split('_') {
        let multi_letter_start = component.find(['s', 'x', 'z']).unwrap_or(component.len());
        let (single_letter, multi_letter) = component.split_at(multi_letter_start);
        if single_letter.contains('c') {
            *extensions |= IsaExtensions::C;
        }
        insert_extension(extensions, without_version(multi_letter));
    }
}

fn insert_extension(extensions: &mut IsaExtensions, name: &str) {
    match name {
        "c" => *extensions |= IsaExtensions::C,
        "zca" => *extensions |= IsaExtensions::ZCA,
        "smaia" => *extensions |= IsaExtensions::SMAIA,
        "svade" => *extensions |= IsaExtensions::SVADE,
        "svadu" => *extensions |= IsaExtensions::SVADU,
        "svpbmt" => *extensions |= IsaExtensions::SVPBMT,
        "zicbom" => *extensions |= IsaExtensions::ZICBOM,
        "zicboz" => *extensions |= IsaExtensions::ZICBOZ,
        "zkr" => *extensions |= IsaExtensions::ZKR,
        _ => {}
    }
}

fn without_version(extension: &str) -> &str {
    let is_digit = |ch: char| ch.is_ascii_digit();
    let without_trailing_digits = extension.trim_end_matches(is_digit);
    if without_trailing_digits == extension {
        return extension;
    }

    match without_trailing_digits.strip_suffix('p') {
        Some(name_and_major) if name_and_major.ends_with(is_digit) => {
            name_and_major.trim_end_matches(is_digit)
        }
        _ => without_trailing_digits,
    }
}
