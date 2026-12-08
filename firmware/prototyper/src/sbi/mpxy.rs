//! Message-proxy shared memory.
//!
//! # References
//!
//! - Specification: [RISC-V SBI MPXY extension](https://docs.riscv.org/reference/sbi/v3.0/ext-mpxy.html) —
//!   shared-memory layout, alignment, and transfer semantics.

use bitflags::bitflags;
use runtime::{
    hart::{HartId, PerHart},
    memory::SupervisorRam,
    rustsbi::{Mpxy, SbiRet},
    sync::SpinLock,
};
use sbi_spec::binary::SharedPtr;

use super::{features, shmem};
use crate::cfg::PAGE_SIZE;

// The MPXY ABI requires at least one 4096-byte page and requires the reported
// size to be a multiple of that page. No channels are exposed yet, so the
// minimum is sufficient.
const SHARED_MEMORY_SIZE: usize = PAGE_SIZE;
const CHANNEL_IDS_HEADER_BYTES: usize = 8;

bitflags! {
    struct ShmemFlags: usize {
        const OVERWRITE_RETURN = 1 << 0;
    }
}

/// Message Proxy extension with per-hart shared memory but no message channels.
pub(super) struct SbiMpxy {
    shmem: PerHart<SpinLock<Option<SupervisorRam>>>,
}

impl SbiMpxy {
    pub(super) fn new() -> runtime::Result<Self> {
        Ok(Self {
            shmem: PerHart::new(|_| SpinLock::new(None))?,
        })
    }

    fn unsupported_channel_operation(&self) -> SbiRet {
        let Ok(hart) = HartId::current() else {
            return SbiRet::failed();
        };
        if self.shmem.get(hart).lock().is_none() {
            return SbiRet::no_shmem();
        }
        SbiRet::not_supported()
    }
}

impl Mpxy for SbiMpxy {
    fn get_shmem_size(&self) -> usize {
        SHARED_MEMORY_SIZE
    }

    fn set_shmem(&self, shared_memory: SharedPtr<u8>, flags: usize) -> SbiRet {
        let Ok(hart) = HartId::current() else {
            return SbiRet::failed();
        };
        let Some(flags) = ShmemFlags::from_bits(flags) else {
            return SbiRet::invalid_param();
        };

        if shmem::is_disable_sentinel(shared_memory) {
            *self.shmem.get(hart).lock() = None;
            return SbiRet::success(0);
        }

        let ram =
            match shmem::validate_region(shared_memory, SHARED_MEMORY_SIZE, SHARED_MEMORY_SIZE) {
                Ok(ram) => ram,
                Err(error) => return error,
            };

        let mut slot = self.shmem.get(hart).lock();
        if flags.contains(ShmemFlags::OVERWRITE_RETURN) {
            let Some(xlen) = features::supervisor_xlen(hart) else {
                return SbiRet::failed();
            };
            // OVERWRITE-RETURN stores the previous address as two little-endian
            // supervisor words, or two all-ones words for a disabled area.
            let previous = slot.map_or(u128::MAX, |old| u128::from(old.range().start().as_u64()));
            if ram
                .write_bytes(0, &previous.to_le_bytes()[..2 * xlen.bytes()])
                .is_err()
            {
                return SbiRet::invalid_address();
            }
        }
        *slot = Some(ram);
        SbiRet::success(0)
    }

    fn get_channel_ids(&self, start_index: u32) -> SbiRet {
        let Ok(hart) = HartId::current() else {
            return SbiRet::failed();
        };
        let Some(ram) = *self.shmem.get(hart).lock() else {
            return SbiRet::no_shmem();
        };
        if start_index != 0 {
            return SbiRet::invalid_param();
        }
        // Zero channels are exposed, so `remaining` and `returned` are both 0.
        if ram.fill_zeros(0, CHANNEL_IDS_HEADER_BYTES).is_err() {
            return SbiRet::failed();
        }
        SbiRet::success(0)
    }

    fn read_attributes(
        &self,
        _channel_id: u32,
        _base_attribute_id: u32,
        _attribute_count: u32,
        _output: SharedPtr<u8>,
    ) -> SbiRet {
        self.unsupported_channel_operation()
    }

    fn write_attributes(
        &self,
        _channel_id: u32,
        _base_attribute_id: u32,
        _attribute_count: u32,
        _input: SharedPtr<u8>,
    ) -> SbiRet {
        self.unsupported_channel_operation()
    }

    fn send_message_with_response(
        &self,
        _channel_id: u32,
        _message_id: u32,
        _message_data_len: usize,
    ) -> SbiRet {
        self.unsupported_channel_operation()
    }

    fn send_message_without_response(
        &self,
        _channel_id: u32,
        _message_id: u32,
        _message_data_len: usize,
    ) -> SbiRet {
        self.unsupported_channel_operation()
    }

    fn get_notification_events(&self, _channel_id: u32) -> SbiRet {
        self.unsupported_channel_operation()
    }
}
