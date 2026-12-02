macro_rules! riscv_only {
    ($body:expr $(, $arg:expr)* $(,)?) => {
        match () {
            #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
            () => $body,
            #[cfg(not(any(target_arch = "riscv32", target_arch = "riscv64")))]
            () => {
                $(let _ = $arg;)*
                panic!("CSR hardware access requires RISC-V")
            }
        }
    };
}
