//! Message-based RPMI CPPC register access.

use alloc::vec;
use rpmi::{cppc, service_group};
use runtime::{
    Error, Result,
    hart::{HartId, HartSet},
};

use super::CppcBackend;
use crate::driver::rpmi::{Deadline, RpmiBinder, RpmiGroup, version_major};

// Bound coldboot even if the controller reports a huge but consistent list.
const HART_LIST_TIMEOUT_US: u64 = 1_000_000;

pub(super) struct RpmiCppc {
    group: RpmiGroup,
    harts: HartSet,
}

impl RpmiCppc {
    pub(super) fn init(binder: &mut RpmiBinder<'_, '_>) -> Result<Option<Self>> {
        let Some(group) = binder.bind_unique("riscv,rpmi-cppc", cppc::SERVICE_GROUP_ID)? else {
            return Ok(None);
        };
        // Firmware binding errors must propagate, but an unusable service is optional.
        match Self::discover(group) {
            Ok(backend) => {
                info!(
                    "CPPC: RPMI backend initialized for {} harts",
                    backend.harts.iter().count()
                );
                Ok(Some(backend))
            }
            Err(error) => {
                warn!("CPPC: RPMI backend unavailable: {error:?}");
                Ok(None)
            }
        }
    }

    fn discover(group: RpmiGroup) -> Result<Self> {
        if version_major(group.version()) != service_group::STANDARD_VERSION_MAJOR {
            return Err(Error::NotSupported);
        }
        let harts = Self::discover_harts(&group)?;

        // If a fast-channel exists, ordinary performance writes may be ignored.
        // Only an explicit negative reply permits a message-only backend.
        let mut reply = [0u32; 9];
        match group.exchange_data(cppc::GET_FAST_CHANNEL_REGION, &[], &mut reply) {
            Err(Error::NotSupported) => Ok(Self { group, harts }),
            Ok(_) => Err(Error::NotSupported),
            Err(error) => Err(error),
        }
    }

    fn discover_harts(group: &RpmiGroup) -> Result<HartSet> {
        let deadline = Deadline::after_us(HART_LIST_TIMEOUT_US)?;
        let mut harts = HartSet::new();
        let mut response = vec![0u32; group.response_words()];
        let mut start = 0u32;
        let mut previous_remaining = None;
        loop {
            let data = group.exchange_data_until(
                cppc::GET_HART_LIST,
                &[start],
                &mut response,
                &deadline,
            )?;
            let &[remaining, returned, ref ids @ ..] = data else {
                return Err(Error::Io);
            };
            let pending = returned.checked_add(remaining).ok_or(Error::Io)?;
            if returned as usize != ids.len()
                || (remaining != 0 && returned == 0)
                || previous_remaining.is_some_and(|count| count != pending)
            {
                return Err(Error::Io);
            }
            // The controller may also manage harts disabled in the firmware FDT.
            for &raw in ids {
                match HartId::from_raw(raw as usize) {
                    Ok(hart) => {
                        harts.insert(hart);
                    }
                    Err(Error::InvalidParam) => continue,
                    Err(error) => return Err(error),
                }
            }
            deadline.check()?;
            if remaining == 0 {
                break;
            }
            previous_remaining = Some(remaining);
            start = start.checked_add(returned).ok_or(Error::Io)?;
        }
        if harts.is_empty() {
            return Err(Error::NotSupported);
        }
        Ok(harts)
    }

    fn target(&self, hart: HartId) -> Result<u32> {
        // Only harts discovered from the controller's 32-bit IDs belong to this set.
        self.harts
            .contains(hart)
            .then_some(hart.raw() as u32)
            .ok_or(Error::NotSupported)
    }
}

impl CppcBackend for RpmiCppc {
    fn probe(&self, hart: HartId, reg_id: u32) -> Result<Option<u32>> {
        let Ok(id) = self.target(hart) else {
            return Ok(None);
        };
        let mut reply = [0u32; 2];
        match self
            .group
            .exchange_data(cppc::PROBE_REG, &[reg_id, id], &mut reply)
        {
            Ok([0]) | Err(Error::NotSupported) => Ok(None),
            Ok([width]) => Ok(Some(*width)),
            Ok(_) => Err(Error::Io),
            Err(error) => Err(error),
        }
    }

    fn read(&self, hart: HartId, reg_id: u32) -> Result<u64> {
        let mut reply = [0u32; 3];
        let request = [reg_id, self.target(hart)?];
        match self
            .group
            .exchange_data(cppc::READ_REG, &request, &mut reply)?
        {
            &[lo, hi] => Ok(u64::from(lo) | (u64::from(hi) << 32)),
            _ => Err(Error::Io),
        }
    }

    fn write(&self, hart: HartId, reg_id: u32, value: u64) -> Result<()> {
        let mut reply = [0u32; 1];
        let request = [
            reg_id,
            self.target(hart)?,
            value as u32,
            (value >> 32) as u32,
        ];
        match self
            .group
            .exchange_data(cppc::WRITE_REG, &request, &mut reply)?
        {
            [] => Ok(()),
            _ => Err(Error::Io),
        }
    }
}
