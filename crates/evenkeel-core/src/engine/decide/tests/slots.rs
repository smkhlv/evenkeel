//! The slots rule and the locks (PROTOCOL.md sections 12.6 and 12.7).

use super::*;
use crate::config::Slots;
use crate::engine::decide::slots::{Asks, held_lock, taken, waits};
use crate::engine::gate::GateReason;

const TWO: Slots = Slots {
    heavy: 2,
    guard: false,
    small: false,
};

fn locks(names: &str) -> Locks {
    Locks::parse(names).unwrap()
}

/// `snap` of a machine with 512 MiB of room under the rule of `s`.
fn slots(s: Slots, tickets: Vec<TicketView>, live: Vec<LiveHold>) -> Snapshot {
    let mut snap = snap(capped(512), tickets, live, 0);
    snap.rule = Rule::Slots(s);
    snap
}

/// A heavy hold far larger than the room.
fn heavy() -> LiveHold {
    holding(1 << 20, 0, 0)
}

fn light() -> LiveHold {
    hold(|b| b.light = true)
}

fn with(n: u32, f: impl FnOnce(&mut TicketView)) -> TicketView {
    let mut t = ticket(n, 256, 0);
    f(&mut t);
    t
}

/// The waiter of ticket 9 needing 1 TiB, far more than any room, changed by `f`.
fn me(f: impl FnOnce(&mut Observer)) -> Observer {
    let mut o = observer(9, 1 << 20, 0);
    f(&mut o);
    o
}

fn first(s: &Snapshot, me: &mut Observer) -> Decision {
    step(s, me, History::default()).0
}

/// A slot is taken by every live hold but a light one and one whose command has exited; a hold
/// that does not parse takes one. A lock is held until the command exits. Mutations: count light
/// holds; let a torn hold take none; keep the lock of an exited command.
#[test]
fn what_takes_a_slot_and_holds_a_lock() {
    use crate::engine::reserve::tests::torn;
    let exited = hold(|b| (b.child_exited, b.locks) = (true, locks("sim")));
    let phone = hold(|b| b.locks = locks("phone"));
    let live = [heavy(), light(), torn(), exited, phone];
    assert_eq!(taken(&live), 3);
    let held = ["phone", "sim", "sim,phone", "stack"].map(|l| {
        let asked = locks(l);
        held_lock(&live, &asked).map(str::to_owned)
    });
    assert_eq!(
        held,
        [Some("phone".into()), None, Some("phone".into()), None]
    );
}

/// Who starts and who waits, whatever memory the run needs: with a slot free the head starts,
/// alone or beside one; with none it waits, and a light one starts; those ahead that are light or
/// wait for a held lock keep no one waiting, any other does; a quiet job and a held lock hold a
/// light run too. Mutations: `>` for `>=` in `held_back`; leave `aside` out of the re-election.
#[test]
fn who_starts_under_the_slots_rule() {
    use Decision::{Admit, Wait};
    let phone = || hold(|b| b.locks = locks("phone"));
    let quiet = || {
        let mut s = slots(TWO, Vec::new(), vec![light()]);
        s.holds.iter_mut().for_each(|h| h.quiet = true);
        s
    };
    let is_light = |o: &mut Observer| o.request.light = true;
    let wants = |o: &mut Observer| o.request.locks = locks("phone");
    let rows: [(&str, Snapshot, Observer, Decision); 12] = [
        (
            "idle",
            slots(TWO, vec![], vec![]),
            me(|_| {}),
            Admit(How::Idle, None),
        ),
        (
            "one free",
            slots(TWO, vec![], vec![heavy()]),
            me(|_| {}),
            Admit(How::Turn, None),
        ),
        (
            "full",
            slots(TWO, vec![], vec![heavy(), heavy()]),
            me(|_| {}),
            Wait(WaitReason::SlotsFull, None),
        ),
        (
            "light, full",
            slots(TWO, vec![ticket(1, 1, 0)], vec![heavy(), heavy()]),
            me(is_light),
            Admit(How::Light, None),
        ),
        (
            "light beside",
            slots(TWO, vec![], vec![heavy(), light(), light()]),
            me(|_| {}),
            Admit(How::Turn, None),
        ),
        (
            "behind a light one",
            slots(TWO, vec![with(1, |t| t.light = true)], vec![heavy()]),
            me(|_| {}),
            Admit(How::Turn, None),
        ),
        (
            "behind one that waits for a lock",
            slots(
                TWO,
                vec![with(1, |t| t.locks = locks("phone"))],
                vec![phone()],
            ),
            me(|_| {}),
            Admit(How::Turn, None),
        ),
        (
            "behind one whose lock is free",
            slots(
                TWO,
                vec![with(1, |t| t.locks = locks("sim"))],
                vec![phone()],
            ),
            me(|_| {}),
            Wait(WaitReason::BehindHead, None),
        ),
        (
            "behind a heavy one",
            slots(TWO, vec![ticket(1, 1, 0)], vec![]),
            me(|_| {}),
            Wait(WaitReason::BehindTicket, None),
        ),
        (
            "its lock is held",
            slots(TWO, vec![], vec![phone()]),
            me(wants),
            Wait(WaitReason::LockHeld, None),
        ),
        (
            "light, its lock is held",
            slots(TWO, vec![], vec![phone()]),
            me(|o| {
                is_light(o);
                wants(o)
            }),
            Wait(WaitReason::LockHeld, None),
        ),
        (
            "light, a quiet job",
            quiet(),
            me(is_light),
            Wait(WaitReason::Quiet, None),
        ),
    ];
    for (name, s, mut o, want) in rows {
        assert_eq!(first(&s, &mut o), want, "{name}");
    }
}

/// Under the memory rule a ticket that waits for a held lock keeps no one behind it waiting
/// either, and a light mark, which no request carries there, means nothing. Mutation: stand aside
/// for a light ticket under any rule.
#[test]
fn a_held_lock_stands_aside_under_the_memory_rule_too() {
    let phone = || hold(|b| b.locks = locks("phone"));
    let at = |t: TicketView| snap(capped(2048), vec![t], vec![phone()], 0);
    let small = || observer(9, 256, 0);
    let s = at(with(1, |t| t.locks = locks("phone")));
    assert_eq!(first(&s, &mut small()), Decision::Admit(How::Turn, None));
    let s = at(with(1, |t| t.light = true));
    assert_eq!(
        first(&s, &mut small()),
        Decision::Wait(WaitReason::BehindHead, None)
    );
}

/// Beside a heavy run nothing heavy starts while the kernel calls the pressure critical; with only
/// light ones, or alone, it does. `guard` also keeps one that lacks the room while the level holds
/// starts, and neither alone. A stopped run coming back obeys its gate beside a heavy one.
/// Mutations: read warning as critical; apply `guard` without the level, or without the room.
#[test]
fn what_memory_still_decides_under_the_slots_rule() {
    use Decision::{Admit, Wait};
    let one = || slots(TWO, vec![], vec![heavy()]);
    let guarded = |live| slots(Slots { guard: true, ..TWO }, vec![], live);
    let critical = |o: &mut Observer| o.pressure = Some(4);
    let level = |o: &mut Observer| o.gate = Gate::Hold(GateReason::WatchLevel);
    let calm = GateReason::RestartCalm {
        left: Duration::from_secs(9),
    };
    let back = |o: &mut Observer| (o.request.restart, o.gate) = (true, Gate::Hold(calm));
    let turn = Admit(How::Turn, None);
    let rows: [(&str, Snapshot, Observer, Decision); 10] = [
        (
            "critical",
            one(),
            me(critical),
            Wait(WaitReason::Pressure, None),
        ),
        ("warning", one(), me(|o| o.pressure = Some(2)), turn),
        ("unread", one(), me(|o| o.pressure = None), turn),
        (
            "critical, light beside",
            slots(TWO, vec![], vec![light()]),
            me(critical),
            turn,
        ),
        (
            "critical, alone",
            slots(TWO, vec![], vec![]),
            me(critical),
            Admit(How::Idle, None),
        ),
        ("a level, no guard", one(), me(level), turn),
        ("guard, no level", guarded(vec![heavy()]), me(|_| {}), turn),
        (
            "guard, a level",
            guarded(vec![heavy()]),
            me(level),
            Wait(WaitReason::RoomShort, None),
        ),
        (
            "guard, a level, room",
            guarded(vec![holding(1, 0, 0)]),
            me(|o| {
                level(o);
                o.request.need = Mib(256)
            }),
            turn,
        ),
        ("back from a stop", one(), me(back), Wait(calm.into(), None)),
    ];
    for (name, s, mut o, want) in rows {
        assert_eq!(first(&s, &mut o), want, "{name}");
    }
}

/// What `admits` says: the machine's memory with a slot free and no one ahead that would keep it
/// waiting, else 0. Mutation: leave the slots out of it.
#[test]
fn admits_all_or_nothing_under_the_slots_rule() {
    let all = Some(i64::try_from(TOTAL.0).unwrap());
    let rows = [
        (slots(TWO, vec![], vec![heavy()]), all),
        (slots(TWO, vec![], vec![heavy(), heavy()]), Some(0)),
        (slots(TWO, vec![ticket(1, 1, 0)], vec![]), Some(0)),
        (slots(TWO, vec![with(1, |t| t.light = true)], vec![]), all),
    ];
    for (i, (s, want)) in rows.into_iter().enumerate() {
        assert_eq!(super::super::admits(&s), want, "{i}");
    }
}

/// When each ticket can expect to start: the runs end after their typical time, or go on for half as
/// long as they have run once they outlive it, each slot goes to the next heavy ticket, a light one
/// needs none, one that asks for a held lock waits for that run too, and past a run that nothing is
/// known of nobody can tell. Mutations: free the slot that ends last first; forget the slots the
/// tickets ahead take; take a run that has outlived its time for ended, its slot and its lock free.
#[test]
fn when_each_waiting_run_can_expect_to_start() {
    let known = |typical, ran| holding(1, typical, ran);
    let t = |n, typical| with(n, |t| t.typical_s = Some(typical).filter(|&s| s > 0));
    let secs = |live: &[LiveHold], tickets: &[TicketView]| {
        let got = waits(TWO, live, tickets.iter().map(Asks::of), NOW);
        got.iter()
            .map(|w| w.map(|w| w.as_secs()))
            .collect::<Vec<_>>()
    };
    let two = [known(140, 40), known(60, 20)];
    let tickets = [
        t(1, 50),
        with(2, |t| t.light = true),
        t(3, 10),
        t(4, 0),
        t(5, 7),
        t(6, 7),
    ];
    // The slots come free at 40 and 100; ticket 1 takes the first until 90, 3 that one until 100,
    // 4 one at 100 for no one knows how long, 5 the other until 107, 6 that one.
    let want = [Some(40), Some(0), Some(90), Some(100), Some(100), Some(107)];
    assert_eq!(secs(&two, &tickets), want);
    assert_eq!(
        secs(&[known(9, 1)], &[t(1, 5), t(2, 5)]),
        [Some(0), Some(5)]
    );
    let late = [known(60, 300), known(60, 200)];
    assert_eq!(secs(&late, &[t(1, 20), t(2, 5)]), [Some(100), Some(120)]);
    let unknown = [holding(1, 0, 0), holding(1, 0, 0)];
    assert_eq!(secs(&unknown, &[t(1, 5)]), [None]);
    let phone = hold(|b| {
        (b.locks, b.typical_s, b.light) = (locks("phone"), 30, true);
        b.start_ns = NOW;
    });
    let waits_for = || with(1, |t| t.locks = locks("phone"));
    let dead = with(2, |t| t.position = 0);
    assert_eq!(secs(&[phone], &[waits_for(), dead]), [Some(30), None]);
    let late = hold(|b| {
        (b.locks, b.typical_s, b.light) = (locks("phone"), 30, true);
        b.start_ns = WallNs(NOW.0 - 90 * S);
    });
    assert_eq!(secs(&[late], &[waits_for()]), [Some(45)]);
}

/// A run that is only asked about stands behind the whole queue: a heavy one waits for the slots
/// the queue leaves, a light one for its lock alone, and a quiet window lets nobody say. Under the
/// memory rule it starts at once where it fits and nobody waits. Under neither does it start at once
/// where the runs that go on have outlived their typical times. Mutations: put it before the queue;
/// forget its locks; take such runs for ended, under one rule or the other.
#[test]
fn when_a_run_that_is_only_asked_about_would_start() {
    let known = |typical, ran| holding(1, typical, ran);
    let secs = |s: &Snapshot, change: &dyn Fn(&mut Request)| {
        let mut req = observer(9, 1, 0).request;
        change(&mut req);
        s.starts_in(&req).map(|d| d.as_secs())
    };
    let heavy = |_: &mut Request| {};
    let light = |r: &mut Request| r.light = true;
    let queued = with(1, |t| t.typical_s = Some(50));
    let full = slots(TWO, vec![queued], vec![known(140, 40), known(60, 20)]);
    assert_eq!(secs(&full, &heavy), Some(90));
    assert_eq!(secs(&full, &light), Some(0));
    let late = slots(TWO, vec![], vec![known(60, 300), known(60, 200)]);
    assert_eq!(secs(&late, &heavy), Some(100));
    let phone = hold(|b| {
        (b.locks, b.typical_s, b.light) = (locks("phone"), 30, true);
        b.start_ns = NOW;
    });
    let mut held = slots(TWO, vec![], vec![phone]);
    assert_eq!(secs(&held, &heavy), Some(0));
    assert_eq!(secs(&held, &|r| r.locks = locks("phone")), Some(30));
    held.holds[0].quiet = true;
    assert_eq!(secs(&held, &light), None);
    let memory = |tickets| snap(capped(512), tickets, vec![], 0);
    assert_eq!(secs(&memory(vec![]), &heavy), Some(0));
    let late = snap(capped(512), vec![], vec![holding(1000, 60, 300)], 0);
    assert_eq!(secs(&late, &heavy), Some(150));
    assert_eq!(secs(&memory(vec![ticket(1, 1, 0)]), &heavy), None);
}
