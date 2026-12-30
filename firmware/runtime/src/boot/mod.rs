//! Firmware startup, device-tree discovery, coldboot/warmboot orchestration, and next-stage entry.

pub use crate::device_tree::DeviceTreeView;
pub use fdt::node::FdtNode;

mod context;
mod dynamic;
pub(crate) mod entry;
mod image;
pub(crate) mod stack;
mod supervisor;

pub use context::{BootConfig, BootInfo, ColdbootHandoff, NextStageSource, NextStageTarget};
pub(crate) use entry::reset_hart_entry;
pub use image::{EmbeddedImage, EmbeddedPayload};
