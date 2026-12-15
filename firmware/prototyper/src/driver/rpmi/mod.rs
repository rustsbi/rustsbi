//! RPMI Base validation and shared request bus for service-group clients.

mod shmem;

use alloc::{format, string::String, sync::Arc, vec::Vec};
use rpmi::{base, service_group, status::Status};
use runtime::{
    Error, Result,
    boot::{ColdbootHandoff, DeviceTreeView, FdtNode},
};

use crate::devicetree::{find_unique, is_compatible, phandle, property_rows};

/// Transport-independent channel for synchronous RPMI normal requests.
pub(crate) trait MessageChannel: Send + Sync {
    /// Maximum number of 32-bit response payload words supported by one message.
    fn response_words(&self) -> usize;

    /// Rings the channel doorbell when the transport supports notification.
    fn notify(&self) -> Result<()> {
        Err(Error::NotSupported)
    }

    /// Sends a normal request and writes the response words (including status) into `response`.
    fn exchange(
        &self,
        group: u16,
        service: u8,
        request: &[u32],
        response: &mut [u32],
    ) -> Result<usize>;
}

/// Shared M-mode RPMI client initialized over a discovered transport.
pub(crate) struct RpmiBus {
    channel: Arc<dyn MessageChannel>,
    fdt_controller: Option<u32>,
}

/// Discovers the platform's M-mode RPMI transport and validates its Base service group.
pub(crate) fn init(
    fdt: &DeviceTreeView<'_>,
    handoff: &mut ColdbootHandoff,
) -> Result<Option<Arc<RpmiBus>>> {
    let Some(discovered) = shmem::discover(fdt)? else {
        return Ok(None);
    };
    let bus = RpmiBus {
        channel: discovered.channel,
        fdt_controller: Some(discovered.controller),
    };
    bus.check_base()?;
    let hidden_nodes = hidden_fdt_nodes(fdt, discovered.controller)?;

    for range in discovered.pmp_ranges.into_iter().flatten() {
        handoff.deny_pmp(range);
    }
    for path in hidden_nodes {
        handoff.hide_fdt_node(path);
    }

    info!(
        "RPMI: M-mode endpoint initialized ({} response words)",
        bus.response_words()
    );
    Ok(Some(Arc::new(bus)))
}

impl RpmiBus {
    /// Finds the enabled FDT service node bound to this controller and `group`.
    #[allow(dead_code)]
    pub(crate) fn find_service_node<'view, 'tree>(
        &self,
        fdt: &'view DeviceTreeView<'tree>,
        compatible: &str,
        group: u16,
    ) -> Result<Option<FdtNode<'view, 'tree>>> {
        let Some(controller) = self.fdt_controller else {
            return Ok(None);
        };
        find_unique(fdt, |node, _| {
            if !is_compatible(node, &[compatible]) {
                return Ok(None);
            }
            let property = node.property("mboxes").ok_or(Error::InvalidParam)?;
            let mut rows = property_rows::<2>(property.value).ok_or(Error::InvalidParam)?;
            match (rows.next(), rows.next()) {
                (Some([id, service_group]), None) if id == controller => {
                    if service_group != u32::from(group) {
                        return Err(Error::InvalidParam);
                    }
                    Ok(Some(node))
                }
                (Some(_), None) => Ok(None),
                _ => Err(Error::InvalidParam),
            }
        })
    }

    /// Probes `group` and returns its version when supported.
    pub(crate) fn probe_group(&self, group: u16) -> Result<Option<u32>> {
        let mut reply = [0u32; 2];
        let version = match self.exchange_data(
            base::SERVICE_GROUP_ID,
            base::PROBE_SERVICE_GROUP,
            &[u32::from(group)],
            &mut reply,
        )? {
            [version] => *version,
            _ => return Err(Error::Io),
        };
        Ok((version != 0).then_some(version))
    }

    pub(crate) fn response_words(&self) -> usize {
        self.channel.response_words()
    }

    #[allow(dead_code)]
    pub(crate) fn notify(&self) -> Result<()> {
        self.channel.notify()
    }

    /// Sends a normal request. The reply includes the leading RPMI status word.
    pub(crate) fn exchange(
        &self,
        group: u16,
        service: u8,
        request: &[u32],
        response: &mut [u32],
    ) -> Result<usize> {
        let len = self.channel.exchange(group, service, request, response)?;
        if len == 0 || len > response.len() {
            return Err(Error::Io);
        }
        Ok(len)
    }

    /// Sends a normal request, checks the RPMI status word, and returns payload words.
    pub(crate) fn exchange_data<'a>(
        &self,
        group: u16,
        service: u8,
        request: &[u32],
        response: &'a mut [u32],
    ) -> Result<&'a [u32]> {
        let len = self.exchange(group, service, request, response)?;
        response_data(&response[..len])
    }

    fn check_base(&self) -> Result<()> {
        let mut version_reply = [0u32; 2];
        let spec_version = match self.exchange_data(
            base::SERVICE_GROUP_ID,
            base::GET_SPEC_VERSION,
            &[],
            &mut version_reply,
        )? {
            [version] => *version,
            _ => return Err(Error::Io),
        };
        if version_major(spec_version) != version_major(base::SPEC_VERSION) {
            return Err(Error::NotSupported);
        }

        if self.probe_group(base::SERVICE_GROUP_ID)?.map(version_major)
            != Some(service_group::STANDARD_VERSION_MAJOR)
        {
            return Err(Error::NotSupported);
        }

        let mut attr_reply = [0u32; 5];
        let &[flags0, _, _, _] = self.exchange_data(
            base::SERVICE_GROUP_ID,
            base::GET_ATTRIBUTES,
            &[],
            &mut attr_reply,
        )?
        else {
            return Err(Error::Io);
        };
        if flags0 & base::ATTRIBUTE_CONTEXT_M_MODE == 0 {
            return Err(Error::NotSupported);
        }
        Ok(())
    }
}

pub(crate) const fn version_major(version: u32) -> u16 {
    (version >> 16) as u16
}

fn hidden_fdt_nodes(fdt: &DeviceTreeView<'_>, controller: u32) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    fdt.try_for_each_enabled_node(|node, _, path| {
        let linked = node
            .property("mboxes")
            .and_then(|prop| property_rows::<2>(prop.value))
            .and_then(|mut rows| {
                let first = rows.next()?;
                rows.next().is_none().then_some(first)
            })
            .is_some_and(|[id, _]| id == controller);
        if phandle(node) == Some(controller) || linked {
            paths.push(format!("/{}", path[1..].join("/")));
        }
        Ok(())
    })?;
    Ok(paths)
}

fn response_data(response: &[u32]) -> Result<&[u32]> {
    let (&status, data) = response.split_first().ok_or(Error::Io)?;
    match status as i32 {
        code if code == Status::Success as i32 => Ok(data),
        code if code == Status::Failed as i32 => Err(Error::Failed),
        code if code == Status::NotSupported as i32 => Err(Error::NotSupported),
        code if code == Status::Timeout as i32 => Err(Error::Timeout),
        code if code == Status::Denied as i32 => Err(Error::Denied),
        code if code == Status::InvalidParam as i32 => Err(Error::InvalidParam),
        code if code == Status::InvalidAddr as i32 => Err(Error::InvalidAddress),
        code if code == Status::InvalidState as i32 => Err(Error::InvalidState),
        code if code == Status::BadRange as i32 => Err(Error::BadRange),
        code if code == Status::Io as i32 => Err(Error::Io),
        _ => Err(Error::Io),
    }
}
