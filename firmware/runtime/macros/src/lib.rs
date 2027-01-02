//! Proc macros for the RustSBI firmware Runtime.
//!
//! [`macro@entry`] generates the reset entry and the first policy handoff.
//! [`macro@sbi_policy`] publishes the SBI dispatcher and exports the linked ecall
//! handler.
//! [`embed_image!`] places an embedded payload or FDT into its linker section
//! without requiring `unsafe` in policy crates.

mod embed;
mod entry;
mod sbi_policy;

/// Marks the firmware policy entry point and emits the architectural `_start`
/// boot sequence.
///
/// The generated entry assembly runs in M-mode, reads the current hart ID from
/// `mhartid` directly (the previous stage does not need to pass the hart ID in
/// `a0`), receives the incoming FDT address in `a1`, and receives the
/// `fw_dynamic` record address in `a2` when `BootConfig::next_stage`
/// selects `NextStageSource::Dynamic`.
///
/// The annotated coldboot function receives `&runtime::boot::BootInfo` and
/// returns `runtime::boot::ColdbootHandoff`, while the `warm_boot` callback
/// takes no arguments and returns `runtime::hart::IsaExtensions`. A
/// `Privilege::Machine` target in `NextStageTarget` is permitted only for the
/// trusted initial boot handoff and is never an S/VS-selectable return mode.
#[proc_macro_attribute]
pub fn entry(
    attribute: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    crate::entry::expand(attribute.into(), item.into()).into()
}

/// Apply this attribute to a non-generic structure implementing
/// `runtime::rustsbi::RustSBI + Sync + 'static`. The generated `publish`
/// method publishes one static instance before any hart handles an SBI call.
/// Exactly one policy must be linked into the firmware.
#[proc_macro_attribute]
pub fn sbi_policy(
    attribute: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    crate::sbi_policy::expand(attribute.into(), item.into()).into()
}

/// Declares a writable `runtime::boot::EmbeddedImage` in `.payload` or an immutable
/// byte array in `.fdt`.
#[proc_macro]
pub fn embed_image(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    crate::embed::expand(input.into()).into()
}
