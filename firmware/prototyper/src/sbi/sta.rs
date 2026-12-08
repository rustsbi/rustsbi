//! Steal-time shared memory.
//!
//! # References
//!
//! - Specification: [RISC-V SBI STA extension](https://docs.riscv.org/reference/sbi/v3.0/ext-steal-time.html) —
//!   shared-memory layout, alignment, and update protocol.

use runtime::rustsbi::{SbiRet, Sta};
use sbi_spec::binary::SharedPtr;

use super::shmem;

const SHMEM_SIZE: usize = 64;

/// Steal-time Accounting extension using supervisor-provided shared memory.
pub(super) struct SbiSta;

impl Sta for SbiSta {
    fn set_shmem(&self, shared_memory: SharedPtr<[u8; SHMEM_SIZE]>, flags: usize) -> SbiRet {
        if flags != 0 {
            return SbiRet::invalid_param();
        }

        if shmem::is_disable_sentinel(shared_memory) {
            return SbiRet::success(0);
        }
        let ram = match shmem::validate_region(shared_memory, SHMEM_SIZE, SHMEM_SIZE) {
            Ok(ram) => ram,
            Err(error) => return error,
        };

        // STA transfers the shared area to firmware for initialization.
        if ram.fill_zeros(0, SHMEM_SIZE).is_err() {
            return SbiRet::invalid_address();
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);

        SbiRet::success(0)
    }
}
