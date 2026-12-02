// rust-lang/rust#155499 made Infallible an alias for `!`.
// rustversion compares the compiler commit date, which precedes the nightly build date.
#[rustversion::all(nightly, before(2026-08-24))]
compile_error!("sbi-spec requires nightly-2026-08-25 or later when using nightly Rust");

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
}
