fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    if rustversion::cfg!(nightly) {
        // rust-lang/rust#155499 made Infallible an alias for `!`.
        // rustversion compares the compiler commit date, which precedes the nightly build date.
        assert!(
            rustversion::cfg!(since(2026 - 08 - 24)),
            "sbi-spec requires nightly-2026-08-25 or later when using nightly Rust"
        );
    }
}
