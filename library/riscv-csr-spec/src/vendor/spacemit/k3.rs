//! SpacemiT K3 application-hart startup registers.
//!
//! [Common controls](https://github.com/riscv-software-src/opensbi/blob/157b2a429811111a83b1c9c38bd5a0355c38fceb/platform/generic/include/spacemit/common.h)
//! and [K3 fields](https://github.com/riscv-software-src/opensbi/blob/157b2a429811111a83b1c9c38bd5a0355c38fceb/platform/generic/include/spacemit/k3.h).

define_csr! {
    /// Physical memory attributes. Probe only on K3 application harts.
    Pmacfg0 { 0x7de, r: usize };
    /// L2 snoop and prefetch setup during reset.
    Ml2setup { 0x7f0 };
    /// L1 cache, predictor and misaligned access setup during reset.
    Msetup { 0x7c0 };
}

impl Pmacfg0 {
    /// Audio buffer and execute-in-place attribute bytes.
    pub const REGION_MASK: u64 = (0xff << 48) | (0xff << 16);
    /// Cacheable audio buffer and I/O execute-in-place region.
    pub const BOOT_ATTRIBUTES: u64 = (0x20 << 48) | (0x22 << 16);
}

impl Ml2setup {
    /// Instruction and translation prefetch on L2 misses.
    pub const PREFETCH: usize = (1 << 16) | (1 << 18);
}

impl Msetup {
    /// Data and instruction caches, branch prediction, prefetch, misaligned access and ECC.
    pub const BOOT_FLAGS: usize = 0x10073;
}
