macro_rules! riscv_only {
    ($body:expr $(, $arg:expr)* $(,)?) => {
        riscv_only!($body, else {
            $(let _ = $arg;)*
            panic!("CSR hardware access requires RISC-V")
        })
    };
    ($body:expr, else $fallback:expr) => {
        match () {
            #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
            () => $body,
            #[cfg(not(any(target_arch = "riscv32", target_arch = "riscv64")))]
            () => $fallback,
        }
    };
}
