//! Build-time configuration, embedded images, and boot config for Runtime's `#[entry]`.

#[cfg(all(feature = "payload", feature = "jump"))]
compile_error!("feature \"payload\" and feature \"jump\" cannot be enabled at the same time");

use static_toml::static_toml;

include!(concat!(env!("OUT_DIR"), "/generated_config.rs"));

#[cfg(any(feature = "payload", feature = "fdt"))]
mod generated {
    #[cfg(feature = "payload")]
    include!(concat!(env!("OUT_DIR"), "/generated_payload.rs"));
    #[cfg(feature = "fdt")]
    include!(concat!(env!("OUT_DIR"), "/generated_fdt.rs"));
}

#[cfg(any(feature = "payload", feature = "jump"))]
use riscv_csr_spec::standard::isa::values::status::Privilege;
use runtime::{
    boot::{BootConfig, NextStageSource, NextStageTarget},
    memory::{PhysAddr, PhysAddrRange},
};

/// Link start address of the firmware image.
pub(crate) const SBI_LINK_START_ADDRESS: usize = CONFIG.link_start_address as usize;
/// Platform page size in bytes.
pub(crate) const PAGE_SIZE: usize = CONFIG.page_size as usize;
/// Default log filter string.
pub(crate) const LOG_LEVEL: &str = CONFIG.log_level;
/// Fixed next-stage entry address for `jump` builds.
#[cfg(feature = "jump")]
pub(crate) const JUMP_ADDRESS: usize = CONFIG.jump_address as usize;
/// Maximum byte range for page-by-page TLB flushes before falling back to a full flush.
pub(crate) const TLB_FLUSH_LIMIT: usize = CONFIG.tlb_flush_limit as usize;

/// Builds the startup configuration passed to Runtime's `#[entry]` bootstrap.
pub(crate) fn boot_config() -> BootConfig {
    let embedded_fdt = {
        #[cfg(feature = "fdt")]
        {
            Some(generated::EMBEDDED_FDT.address())
        }
        #[cfg(not(feature = "fdt"))]
        {
            None
        }
    };

    let next_stage_fdt = FDT_HANDOFF.map(|(address, capacity)| {
        let start = PhysAddr::try_from(address).expect("configured FDT handoff address fits XLEN");
        let len = usize::try_from(capacity).expect("configured FDT handoff capacity fits usize");
        PhysAddrRange::from_start_len(start, len).expect("configured FDT handoff range is valid")
    });

    let next_stage = cfg_select! {
        feature = "payload" => NextStageSource::Static(NextStageTarget {
            mode: Privilege::Supervisor,
            entry: generated::PAYLOAD_IMAGE.address(),
        }),
        feature = "jump" => NextStageSource::Static(NextStageTarget {
            mode: Privilege::Supervisor,
            entry: PhysAddr::new(JUMP_ADDRESS),
        }),
        _ => NextStageSource::Dynamic {
            validate: validate_dynamic_target,
        },
    };

    BootConfig {
        init_heap: crate::heap::init,
        embedded_fdt,
        next_stage_fdt,
        next_stage,
    }
}

#[cfg(not(any(feature = "payload", feature = "jump")))]
fn validate_dynamic_target(target: NextStageTarget) -> bool {
    let address = target.entry.as_u64();
    CONFIG
        .next_addr
        .iter()
        .any(|range| (range.start as u64..range.end as u64).contains(&address))
}
