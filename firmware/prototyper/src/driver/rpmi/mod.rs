//! Shared RPMI client and service-group binding.

mod fdt;
mod shmem;

use alloc::{boxed::Box, sync::Arc};
use rpmi::{base, service_group, status::Status};
use runtime::{Error, Result};

pub(crate) use fdt::RpmiBinder;

/// Transport-independent channel for synchronous RPMI normal requests.
trait MessageChannel: Send + Sync {
    /// Maximum number of 32-bit response payload words supported by one message.
    fn response_words(&self) -> usize;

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
struct RpmiBus {
    channel: Box<dyn MessageChannel>,
}

impl RpmiBus {
    fn bind_group(self: &Arc<Self>, group: u16) -> Result<Option<RpmiGroup>> {
        let Some(version) = self.probe_group(group)? else {
            return Ok(None);
        };
        Ok(Some(RpmiGroup {
            bus: self.clone(),
            id: group,
            version,
        }))
    }

    /// Probes `group` and returns its version when supported.
    fn probe_group(&self, group: u16) -> Result<Option<u32>> {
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

    /// Sends a normal request, checks the RPMI status word, and returns payload words.
    fn exchange_data<'a>(
        &self,
        group: u16,
        service: u8,
        request: &[u32],
        response: &'a mut [u32],
    ) -> Result<&'a [u32]> {
        let len = self.channel.exchange(group, service, request, response)?;
        response_data(response.get(..len).ok_or(Error::Io)?)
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

/// A service group already associated with an RPMI transport and version.
pub(crate) struct RpmiGroup {
    bus: Arc<RpmiBus>,
    id: u16,
    version: u32,
}

impl RpmiGroup {
    pub(crate) const fn version(&self) -> u32 {
        self.version
    }

    pub(crate) fn response_words(&self) -> usize {
        self.bus.channel.response_words()
    }

    pub(crate) fn exchange_data<'a>(
        &self,
        service: u8,
        request: &[u32],
        response: &'a mut [u32],
    ) -> Result<&'a [u32]> {
        self.bus.exchange_data(self.id, service, request, response)
    }
}

pub(crate) const fn version_major(version: u32) -> u16 {
    (version >> 16) as u16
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
