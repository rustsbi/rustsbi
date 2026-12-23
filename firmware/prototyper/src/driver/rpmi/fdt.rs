//! Coldboot binding for firmware clients of RPMI shared-memory controllers.

use alloc::{boxed::Box, format, sync::Arc, vec::Vec};
use runtime::{
    Error, Result,
    boot::{ColdbootHandoff, DeviceTreeView, FdtNode},
    memory::{MmioRegion, ShmemRegion},
};

use super::{MessageChannel, RpmiBus, RpmiGroup, shmem};
use crate::devicetree::{find_unique, is_compatible, phandle, u32_property};

struct Controller {
    phandle: u32,
    // A failed BASE handshake must not cause another client to reclaim the queues.
    bus: Option<Arc<RpmiBus>>,
}

/// Resolves firmware clients during coldboot. Only bound groups retain the bus.
pub(crate) struct RpmiBinder<'a, 'dt> {
    fdt: &'a DeviceTreeView<'dt>,
    handoff: &'a mut ColdbootHandoff,
    controllers: Vec<Controller>,
}

impl<'a, 'dt> RpmiBinder<'a, 'dt> {
    pub(crate) fn new(fdt: &'a DeviceTreeView<'dt>, handoff: &'a mut ColdbootHandoff) -> Self {
        Self {
            fdt,
            handoff,
            controllers: Vec::new(),
        }
    }

    /// For drivers that support at most one enabled client of this kind.
    /// Invalid firmware bindings stop coldboot; unavailable groups are optional.
    pub(crate) fn bind_unique(
        &mut self,
        compatible: &str,
        expected_group: u16,
    ) -> Result<Option<RpmiGroup>> {
        let client = find_unique(self.fdt, |node, _| {
            Ok(is_compatible(node, &[compatible]).then_some(node))
        })?;
        let Some(client) = client else {
            return Ok(None);
        };
        self.bind_client(client, expected_group)
    }

    fn bind_client(
        &mut self,
        client: FdtNode<'_, 'dt>,
        expected_group: u16,
    ) -> Result<Option<RpmiGroup>> {
        let mboxes = client.property("mboxes").ok_or(Error::InvalidParam)?;
        let ([provider, group], []) = mboxes.value.as_chunks::<4>() else {
            return Err(Error::InvalidParam);
        };
        if u32::from_be_bytes(*group) != u32::from(expected_group) {
            return Err(Error::InvalidParam);
        }

        let id = u32::from_be_bytes(*provider);
        let Some(bus) = self.controller(id)? else {
            return Ok(None);
        };
        match bus.bind_group(expected_group) {
            Ok(group) => Ok(group),
            Err(error) => {
                warn!("RPMI: group {expected_group:#x} unavailable on {id:#x}: {error:?}");
                Ok(None)
            }
        }
    }

    fn controller(&mut self, id: u32) -> Result<Option<Arc<RpmiBus>>> {
        if let Some(controller) = self.controllers.iter().find(|c| c.phandle == id) {
            return Ok(controller.bus.clone());
        }

        let node = find_unique(self.fdt, |node, _| {
            Ok((phandle(node) == Some(id)).then_some(node))
        })?
        .ok_or(Error::InvalidParam)?;
        if !is_compatible(node, &["riscv,rpmi-shmem-mbox"])
            || u32_property(node, "#mbox-cells") != Some(1)
        {
            return Err(Error::InvalidParam);
        }

        // The platform assigns this transport to firmware through the client.
        // Protect it even if the first BASE request times out.
        for window in self.fdt.regs(node)? {
            self.handoff.deny_pmp(window.as_range());
        }
        self.fdt.try_for_each_enabled_node(|node, _, path| {
            let linked = node
                .property("mboxes")
                .is_some_and(|mboxes| mboxes.value.starts_with(&id.to_be_bytes()));
            if phandle(node) == Some(id) || linked {
                self.handoff
                    .hide_fdt_node(format!("/{}", path[1..].join("/")));
            }
            Ok(())
        })?;

        let channel = open_mailbox(self.fdt, node)?;
        let bus = RpmiBus { channel };
        let bus = match bus.check_base() {
            Ok(()) => Some(Arc::new(bus)),
            Err(error) => {
                warn!("RPMI: BASE unavailable on {id:#x}: {error:?}");
                None
            }
        };
        self.controllers.push(Controller {
            phandle: id,
            bus: bus.clone(),
        });
        Ok(bus)
    }
}

fn open_mailbox(
    fdt: &DeviceTreeView<'_>,
    node: FdtNode<'_, '_>,
) -> Result<Box<dyn MessageChannel>> {
    let slot_size = u32_property(node, "riscv,slot-size").ok_or(Error::InvalidParam)? as usize;
    let request = fdt
        .reg_by_name(node, "a2p-req")?
        .ok_or(Error::InvalidParam)?;
    let ack = fdt
        .reg_by_name(node, "p2a-ack")?
        .ok_or(Error::InvalidParam)?;
    // Claim the reverse channel as well, although this client only initiates requests.
    match (
        fdt.reg_by_name(node, "p2a-req")?,
        fdt.reg_by_name(node, "a2p-ack")?,
    ) {
        (Some(request), Some(ack)) => {
            ShmemRegion::acquire(request)?;
            ShmemRegion::acquire(ack)?;
        }
        (None, None) => {}
        _ => return Err(Error::InvalidParam),
    }
    let doorbell = match fdt.reg_by_name(node, "a2p-doorbell")? {
        Some(reg) => Some((
            MmioRegion::acquire(reg)?,
            u32_property(node, "riscv,a2p-doorbell-value").unwrap_or(1),
        )),
        None => None,
    };
    shmem::init(
        slot_size,
        ShmemRegion::acquire(request)?,
        ShmemRegion::acquire(ack)?,
        doorbell,
    )
}
