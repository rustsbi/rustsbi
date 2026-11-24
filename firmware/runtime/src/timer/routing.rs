//! Pure routing and shared-counter validation for multi-node machine timers.

use alloc::{boxed::Box, vec::Vec};

use crate::{Error, Result, memory::PhysAddrRange};

/// Validated hart-to-timer routing and optional shared `mtime` owner index.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TimerGroupPlan {
    /// Timer node index assigned to each hart index (`0..hart_count`).
    pub hart_timer: Box<[usize]>,
    /// Index of the single timer node retaining ownership of a shared `mtime` window.
    pub shared_time_owner: Option<usize>,
}

/// Validates disjoint complete hart coverage and single-timebase `mtime` sharing.
///
/// Returns [`Error::InvalidArgs`] when `hart_count` or `node_count` is zero,
/// `node_times.len() != node_count`, any hart is uncovered or covered by more
/// than one node, or multiple nodes declare distinct `mtime` windows.
pub fn plan_timer_group<F>(
    hart_count: usize,
    node_count: usize,
    mut node_covers_hart_fn: F,
    node_times: &[Option<PhysAddrRange>],
) -> Result<TimerGroupPlan>
where
    F: FnMut(usize, usize) -> bool,
{
    if hart_count == 0 || node_count == 0 || node_times.len() != node_count {
        return Err(Error::InvalidArgs);
    }

    let mut routing = alloc::vec![None; hart_count];
    for node_idx in 0..node_count {
        for (hart_idx, slot) in routing.iter_mut().enumerate() {
            if node_covers_hart_fn(node_idx, hart_idx) && slot.replace(node_idx).is_some() {
                return Err(Error::InvalidArgs);
            }
        }
    }
    let hart_timer = routing
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or(Error::InvalidArgs)?
        .into_boxed_slice();

    let mut shared_time: Option<(usize, PhysAddrRange)> = None;
    for (node_idx, &time) in node_times.iter().enumerate() {
        let Some(window) = time else {
            continue;
        };
        match shared_time {
            None => shared_time = Some((node_idx, window)),
            Some((_, expected)) if expected == window => {}
            Some(_) => return Err(Error::InvalidArgs),
        }
    }

    Ok(TimerGroupPlan {
        hart_timer,
        shared_time_owner: shared_time.map(|(owner, _)| owner),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::PhysAddr;

    fn mtime(base: usize) -> Option<PhysAddrRange> {
        Some(PhysAddrRange::from_start_len(PhysAddr::new(base), size_of::<u64>()).unwrap())
    }

    #[test]
    fn plans_valid_single_and_multi_node_groups() {
        let shared = mtime(0x0200_bff8);
        let single = plan_timer_group(4, 1, |n, h| n == 0 && h < 4, &[shared]).unwrap();
        assert_eq!(
            (&*single.hart_timer, single.shared_time_owner),
            (&[0; 4][..], Some(0))
        );

        let clustered = plan_timer_group(64, 16, |n, h| h / 4 == n, &[None; 16]).unwrap();
        assert_eq!(clustered.shared_time_owner, None);
        assert_eq!((clustered.hart_timer[0], clustered.hart_timer[63]), (0, 15));

        let multi = plan_timer_group(6, 3, |n, h| h / 2 == n, &[None, shared, shared]).unwrap();
        assert_eq!(
            (&*multi.hart_timer, multi.shared_time_owner),
            (&[0, 0, 1, 1, 2, 2][..], Some(1))
        );
    }

    #[test]
    fn rejects_invalid_group_inputs() {
        let distinct = [mtime(0x0200_bff8), mtime(0x0201_bff8)];
        let bad = [
            plan_timer_group(4, 2, |n, h| h / 2 == n, &distinct),
            plan_timer_group(4, 2, |n, h| h <= 2 && n <= 1, &[None; 2]),
            plan_timer_group(4, 2, |n, h| n == 0 && h < 3, &[None; 2]),
            plan_timer_group(0, 1, |_, _| false, &[None]),
            plan_timer_group(1, 0, |_, _| false, &[]),
            plan_timer_group(2, 2, |n, h| n == h, &[None]),
        ];
        assert!(bad.into_iter().all(|r| r == Err(Error::InvalidArgs)));
    }
}
