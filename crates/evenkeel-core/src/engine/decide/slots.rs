//! The slots rule and the locks (PROTOCOL.md sections 12.6 and 12.7): how many heavy runs go on,
//! whether one more may start, and when each waiting one can expect to.

use std::time::Duration;

use crate::config::{Rule, Slots};
use crate::engine::decide::history::History;
use crate::engine::decide::{Decision, How, Observer, over, reelect};
use crate::engine::gate::{Gate, GateReason};
use crate::engine::report::{Snapshot, TicketView, WaitReason};
use crate::engine::reserve::likely_left_s;
use crate::spec::{Locks, WallNs};
use crate::store::holds::LiveHold;
use crate::wire::bodies::Hold;

/// The kernel's memory pressure level at which nothing heavy starts beside a heavy run.
const CRITICAL: u32 = 4;

/// How many slots the live holds take: one each, but for a light run and one whose command has
/// exited. A hold whose body does not parse takes one: unknown is not light.
pub fn taken(live: &[LiveHold]) -> usize {
    live.iter()
        .filter(|h| h.body.as_ref().is_none_or(heavy))
        .count()
}

fn heavy(b: &Hold) -> bool {
    !b.light && !b.child_exited
}

/// The lock among `locks` that a run has whose command has not exited: a process the command left
/// behind keeps the hold, and neither a slot nor a lock.
pub fn held_lock<'a>(live: &[LiveHold], locks: &'a Locks) -> Option<&'a str> {
    let bodies = live.iter().filter_map(|h| h.body.as_ref());
    let running = bodies.filter(|b| !b.child_exited);
    running.into_iter().find_map(|b| locks.shared(&b.locks))
}

/// Why the slots `s` hold back a run beside the holds of `snap`, `light` or not.
pub(super) fn held_back(s: Slots, snap: &Snapshot, light: bool) -> Option<WaitReason> {
    let full = taken(&snap.live) >= usize::try_from(s.heavy).unwrap_or(usize::MAX);
    (full && !light).then_some(WaitReason::SlotsFull)
}

/// Whether the ticket `t` keeps no one behind it waiting: under the slots rule a light run, which
/// starts whatever is ahead of it, and under any rule one that waits for a held lock.
pub(super) fn aside(snap: &Snapshot, t: &TicketView) -> bool {
    let light = t.light && matches!(snap.rule, Rule::Slots(_));
    light || held_lock(&snap.live, &t.locks).is_some()
}

/// The rest of an attempt under the slots rule, with a slot free: a light run starts; a heavy one
/// waits behind the first live ticket ahead that does not stand aside; and beside a heavy run it
/// waits while the kernel calls the memory pressure critical, with `guard` while its need is over
/// the room and the machine stalls, and as a stopped run coming back until the level gate lets it.
pub(super) fn attempt(
    s: Slots,
    snap: &Snapshot,
    me: &Observer,
    ahead: &[TicketView],
    h: &mut History,
) -> Decision {
    let req = &me.request;
    if req.light {
        return Decision::Admit(How::Light, None);
    }
    if reelect(snap, ahead, h, &mut |_, _| {}).is_some() {
        return Decision::Wait(WaitReason::BehindHead, None);
    }
    if taken(&snap.live) > 0 {
        let room = snap.mem.as_ref().and_then(|m| m.room);
        let short = room.is_some_and(|room| over(req.need.0, room));
        let stalls = me.gate == Gate::Hold(GateReason::WatchLevel);
        let why = match me.gate {
            _ if me.pressure.is_some_and(|p| p >= CRITICAL) => Some(WaitReason::Pressure),
            _ if s.guard && short && stalls => Some(WaitReason::RoomShort),
            Gate::Hold(why) if req.restart => Some(why.into()),
            _ => None,
        };
        if let Some(why) = why {
            return Decision::Wait(why, None);
        }
    }
    let how = match snap.live.is_empty() {
        true => How::Idle,
        false => How::Turn,
    };
    Decision::Admit(how, None)
}

/// What a run in the queue waits by.
pub struct Asks<'a> {
    /// Somebody still waits with its ticket.
    pub live: bool,
    pub light: bool,
    pub locks: &'a Locks,
    /// 0 where nothing says.
    pub typical_s: u64,
}

impl Asks<'_> {
    pub fn of(t: &TicketView) -> Asks<'_> {
        Asks {
            live: t.position != 0,
            light: t.light,
            locks: &t.locks,
            typical_s: t.typical_s.unwrap_or(0),
        }
    }
}

/// When each of the live runs of `queue`, in its order, can expect to start at `now` under the
/// slots `s`, if those ahead of it take their typical times and the runs that go on end as
/// [`likely_left_s`] says: `None` where nothing says when a slot, or its lock, comes free. A dead
/// one has none.
pub fn waits<'a>(
    s: Slots,
    live: &[LiveHold],
    queue: impl Iterator<Item = Asks<'a>>,
    now: WallNs,
) -> Vec<Option<Duration>> {
    let known = |typical: u64, left: u64| (typical > 0).then_some(left);
    let bodies = || live.iter().map(|h| h.body.as_ref());
    // When each run that takes a slot ends, in seconds from now, `None` when nothing says.
    let mut ends: Vec<Option<u64>> = bodies()
        .filter(|b| b.is_none_or(heavy))
        .map(|b| b.and_then(|b| known(b.typical_s, likely_left_s(b, now))))
        .collect();
    let slots = usize::try_from(s.heavy).unwrap_or(usize::MAX);
    let wait = |t: Asks<'_>| {
        if !t.live {
            return None;
        }
        let mut start = Some(0);
        for b in bodies().flatten().filter(|b| !b.child_exited) {
            if t.locks.shared(&b.locks).is_some() {
                start = start
                    .zip(known(b.typical_s, likely_left_s(b, now)))
                    .map(max);
            }
        }
        if !t.light {
            // The runs that end first make room, until one slot is free.
            while ends.len() >= slots {
                let first = (ends.iter().enumerate())
                    .filter_map(|(i, end)| end.map(|end| (end, i)))
                    .min();
                let Some((end, i)) = first else {
                    start = None;
                    break;
                };
                ends.swap_remove(i);
                start = start.map(|s| s.max(end));
            }
            let typical = t.typical_s;
            ends.push(start.and_then(|s| known(typical, s.saturating_add(typical))));
        }
        start.map(Duration::from_secs)
    };
    queue.map(wait).collect()
}

fn max((a, b): (u64, u64)) -> u64 {
    a.max(b)
}
