//! SBI SSE argument and result adaptation.

use core::ops::Range;
use runtime::{
    Result,
    hart::HartId,
    memory::{PhysAddr, SupervisorRam},
    rustsbi::{SbiRet, Sse, spec::binary::SharedPtr},
};

mod events;
pub(super) use events::has_running;
use events::{ATTR_COUNT, EventService};

/// Supervisor Software Events extension backed by Runtime event delivery.
pub(super) struct SbiSse {
    events: &'static EventService,
}

impl SbiSse {
    pub(super) fn init() -> Result<Self> {
        Ok(Self {
            events: EventService::init()?,
        })
    }
}

fn attribute_buffer(
    base: u32,
    count: u32,
    ptr: SharedPtr<u8>,
) -> Result<(Range<usize>, SupervisorRam, usize), SbiRet> {
    if count == 0 {
        return Err(SbiRet::invalid_param());
    }
    let end = base
        .checked_add(count)
        .filter(|&end| end as usize <= ATTR_COUNT)
        .ok_or_else(SbiRet::bad_range)? as usize;
    let width = HartId::current_supervisor_xlen()
        .ok_or_else(SbiRet::failed)?
        .bytes();
    if !PhysAddr::new(ptr.phys_addr_lo()).is_aligned_to(width) {
        return Err(SbiRet::invalid_address());
    }
    let indices = base as usize..end;
    let len = indices.len() * width;
    let ram = super::shmem::validate_ram(ptr.phys_addr_lo(), ptr.phys_addr_hi(), len)
        .map_err(|_| SbiRet::invalid_address())?;
    Ok((indices, ram, width))
}

fn sbi_result(result: Result<()>) -> SbiRet {
    result.map_or_else(SbiRet::from, |()| SbiRet::success(0))
}

impl Sse for SbiSse {
    fn read_attrs(&self, id: u32, base: u32, count: u32, ptr: SharedPtr<u8>) -> SbiRet {
        let (indices, ram, width) = match attribute_buffer(base, count, ptr) {
            Ok(buffer) => buffer,
            Err(error) => return error,
        };
        let attrs = match self.events.read_attrs(id) {
            Ok(attrs) => attrs,
            Err(error) => return SbiRet::from(error),
        };
        let start = indices.start * width;
        let len = ram.range().size();
        let write = |bytes: &[u8]| ram.write_bytes(0, &bytes[start..start + len]);
        let result = if width == size_of::<u64>() {
            write(attrs.map(|word| (word as u64).to_le_bytes()).as_flattened())
        } else {
            write(attrs.map(|word| (word as u32).to_le_bytes()).as_flattened())
        };
        result.map_or_else(|_| SbiRet::invalid_address(), |()| SbiRet::success(0))
    }

    fn write_attrs(&self, id: u32, base: u32, count: u32, ptr: SharedPtr<u8>) -> SbiRet {
        let (indices, ram, width) = match attribute_buffer(base, count, ptr) {
            Ok(buffer) => buffer,
            Err(error) => return error,
        };
        let mut bytes = [0; ATTR_COUNT * size_of::<u64>()];
        let bytes = &mut bytes[..indices.len() * width];
        if ram.read_bytes(0, bytes).is_err() {
            return SbiRet::invalid_address();
        }
        let mut values = [0; ATTR_COUNT];
        for (value, encoded) in values.iter_mut().zip(bytes.chunks_exact(width)) {
            let mut word = [0; size_of::<u64>()];
            word[..width].copy_from_slice(encoded);
            *value = u64::from_le_bytes(word) as usize;
        }
        sbi_result(
            self.events
                .write_attrs(id, indices.start, &values[..indices.len()]),
        )
    }

    fn register(&self, id: u32, pc: usize, arg: usize) -> SbiRet {
        sbi_result(self.events.register(id, pc, arg))
    }

    fn unregister(&self, id: u32) -> SbiRet {
        sbi_result(self.events.unregister(id))
    }

    fn enable(&self, id: u32) -> SbiRet {
        sbi_result(self.events.enable(id))
    }

    fn disable(&self, id: u32) -> SbiRet {
        sbi_result(self.events.disable(id))
    }

    fn complete(&self) -> SbiRet {
        if let Some(interrupted) = self.events.complete() {
            runtime::sse::stage_completion(interrupted);
        }
        SbiRet::success(0)
    }

    fn inject(&self, id: u32, hart: usize) -> SbiRet {
        sbi_result(self.events.inject(id, hart))
    }

    fn hart_unmask(&self) -> SbiRet {
        sbi_result(self.events.hart_unmask())
    }

    fn hart_mask(&self) -> SbiRet {
        sbi_result(self.events.hart_mask())
    }
}
