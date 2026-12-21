//! Shared RPMI client and service-group binding.

mod fdt;
mod shmem;

use alloc::{boxed::Box, sync::Arc};
use rpmi::{base, service_group, status::Status};
use runtime::{Error, Result, timer};

pub(crate) use fdt::RpmiBinder;

fn timeout_ticks(us: u64) -> Result<u64> {
    let hz = crate::harts::timebase_frequency_hz().ok_or(Error::InvalidState)?;
    u64::from(hz)
        .checked_mul(us)
        .filter(|&ticks| ticks != 0)
        .map(|ticks| ticks.div_ceil(1_000_000))
        .ok_or(Error::InvalidParam)
}

/// A single time budget can span several requests without extending transport timeouts.
pub(crate) struct Deadline {
    start: u64,
    ticks: u64,
}

impl Deadline {
    pub(crate) fn after_us(us: u64) -> Result<Self> {
        Self::start(timeout_ticks(us)?, None)
    }

    fn start(ticks: u64, limit: Option<&Self>) -> Result<Self> {
        let start = timer::now()?.ok_or(Error::Io)?;
        let ticks = match limit {
            Some(limit) => ticks.min(limit.remaining(start)?),
            None => ticks,
        };
        Ok(Self { start, ticks })
    }

    fn remaining(&self, now: u64) -> Result<u64> {
        self.ticks
            .checked_sub(now.wrapping_sub(self.start))
            .filter(|&ticks| ticks != 0)
            .ok_or(Error::Timeout)
    }

    pub(crate) fn check(&self) -> Result<()> {
        self.remaining(timer::now()?.ok_or(Error::Io)?).map(|_| ())
    }
}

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
        limit: Option<&Deadline>,
    ) -> Result<usize>;
}

impl dyn MessageChannel {
    /// Checks the RPMI status word and returns the remaining payload.
    fn exchange_data<'a>(
        &self,
        group: u16,
        service: u8,
        request: &[u32],
        response: &'a mut [u32],
        limit: Option<&Deadline>,
    ) -> Result<&'a [u32]> {
        let len = self.exchange(group, service, request, response, limit)?;
        response_data(response.get(..len).ok_or(Error::Io)?)
    }
}

/// Shared M-mode RPMI client initialized over a discovered transport.
struct RpmiBus {
    channel: Box<dyn MessageChannel>,
    spec_version: u32,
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
        let version = match self.channel.exchange_data(
            base::SERVICE_GROUP_ID,
            base::PROBE_SERVICE_GROUP,
            &[u32::from(group)],
            &mut reply,
            None,
        )? {
            [version] => *version,
            _ => return Err(Error::Io),
        };
        if version > self.spec_version {
            return Err(Error::NotSupported);
        }
        Ok((version != 0).then_some(version))
    }

    fn new(channel: Box<dyn MessageChannel>) -> Result<Self> {
        let mut version_reply = [0u32; 2];
        let spec_version = match channel.exchange_data(
            base::SERVICE_GROUP_ID,
            base::GET_SPEC_VERSION,
            &[],
            &mut version_reply,
            None,
        )? {
            [version] => *version,
            _ => return Err(Error::Io),
        };
        if version_major(spec_version) != version_major(base::SPEC_VERSION) {
            return Err(Error::NotSupported);
        }

        let bus = Self {
            channel,
            spec_version,
        };
        if bus.probe_group(base::SERVICE_GROUP_ID)?.map(version_major)
            != Some(service_group::STANDARD_VERSION_MAJOR)
        {
            return Err(Error::NotSupported);
        }

        let mut attr_reply = [0u32; 5];
        let &[flags0, _, _, _] = bus.channel.exchange_data(
            base::SERVICE_GROUP_ID,
            base::GET_ATTRIBUTES,
            &[],
            &mut attr_reply,
            None,
        )?
        else {
            return Err(Error::Io);
        };
        if flags0 & base::ATTRIBUTE_CONTEXT_M_MODE == 0 {
            return Err(Error::NotSupported);
        }
        Ok(bus)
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
        self.bus
            .channel
            .exchange_data(self.id, service, request, response, None)
    }

    pub(crate) fn exchange_data_until<'a>(
        &self,
        service: u8,
        request: &[u32],
        response: &'a mut [u32],
        deadline: &Deadline,
    ) -> Result<&'a [u32]> {
        self.bus
            .channel
            .exchange_data(self.id, service, request, response, Some(deadline))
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
