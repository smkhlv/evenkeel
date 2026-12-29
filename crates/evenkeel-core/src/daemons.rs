//! The build daemons that work for a command from outside its process tree (PROTOCOL.md section
//! 23.1). A Gradle client hands its build to a daemon over a loopback connection, and that daemon
//! hands Kotlin to another one: most of the build's memory is theirs, and the client's tree shows
//! none of it. [`linked`] finds them in one listing of the process table, from each process's
//! connections and main class; it reads nothing itself.

use std::collections::{BTreeSet, HashMap};

use evenkeel_sys::proc::ProcEntry;
use serde::Serialize;

use crate::memsample::{children, descendants, name};

/// The program every known daemon runs as, and so does every client of one.
pub(crate) const PROGRAM: &[u8] = b"java";
/// The main class of each kind, an argument of its own on the daemon's command line: a Java program
/// that is none of these (a language server, a database under test) is never counted, whoever is
/// connected to it.
pub const MAIN_CLASSES: [&str; 2] = [
    "org.gradle.launcher.daemon.bootstrap.GradleDaemon",
    "org.jetbrains.kotlin.daemon.KotlinCompileDaemon",
];

/// A daemon evenkeel knows, in the order of [`MAIN_CLASSES`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Serves one build at a time.
    Gradle,
    /// Compiles for any number of Gradle daemons at once.
    Kotlin,
}

impl Kind {
    /// The kind whose main class stands at `i` in [`MAIN_CLASSES`].
    pub fn at(i: usize) -> Option<Kind> {
        [Kind::Gradle, Kind::Kotlin].get(i).copied()
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Gradle => "Gradle",
            Kind::Kotlin => "Kotlin",
        }
    }
}

/// A daemon that works for a command: its process, that one with every process below it but those of
/// another daemon, sorted, and whether a Gradle daemon that works for someone else is connected to
/// it too. A Gradle daemon's workers are its children, and so is the Kotlin daemon it started, which
/// counts by itself and only while it is linked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Linked {
    pub kind: Kind,
    pub pid: i32,
    pub pids: Vec<i32>,
    pub shared: bool,
}

/// What [`linked`] asks of a process: the kind of daemon a Java process is, and the connections of
/// one over the loopback, each as its own port and its peer's.
pub trait Ask {
    fn kind(&mut self, p: &ProcEntry) -> Option<Kind>;
    fn links(&mut self, pid: i32) -> Vec<(u16, u16)>;
}

/// The daemons in `procs` that work for the command whose processes are `tree`, sorted: those a Java
/// process of the tree is connected to, and the Kotlin daemons one of those Gradle daemons, or a
/// process below it, is connected to. Nothing is followed from a Kotlin daemon: its connections lead
/// to every Gradle daemon it serves, other builds' too. A daemon of another user is none. A tree
/// without a Java process asks nothing.
pub fn linked(procs: &[ProcEntry], tree: &[i32], ask: &mut dyn Ask) -> Vec<Linked> {
    let java = |p: &&ProcEntry| name(p) == PROGRAM;
    let inside = |p: &&ProcEntry| tree.binary_search(&p.pid).is_ok();
    let clients: Vec<&ProcEntry> = procs.iter().filter(java).filter(inside).collect();
    let Some(client) = clients.first() else {
        return Vec::new();
    };
    let daemons: Vec<(&ProcEntry, Kind)> = procs
        .iter()
        .filter(java)
        .filter(|p| !inside(p) && same_user(p, client))
        .filter_map(|p| Some((p, ask.kind(p)?)))
        .collect();
    if daemons.is_empty() {
        return Vec::new();
    }
    // Each daemon's end of its connections names it: the other end holds the pair turned round.
    let mut ends = HashMap::new();
    for (i, (p, _)) in daemons.iter().enumerate() {
        ends.extend(ask.links(p.pid).into_iter().map(|end| (end, i)));
    }
    let peer = |&(own, theirs): &(u16, u16)| ends.get(&(theirs, own)).copied();
    let mut reached = BTreeSet::new();
    for c in &clients {
        reached.extend(ask.links(c.pid).iter().filter_map(peer));
    }
    let mut children = children(procs);
    let known = |pid: &i32| daemons.iter().any(|(p, _)| p.pid == *pid);
    children
        .values_mut()
        .for_each(|c| c.retain(|pid| !known(pid)));
    let kind = |i: usize| daemons.get(i).map(|d| d.1);
    for i in reached.clone() {
        let Some((p, Kind::Gradle)) = daemons.get(i) else {
            continue;
        };
        let below = descendants(p.pid, &children);
        let workers = |p: &&ProcEntry| below.binary_search(&p.pid).is_ok();
        for w in procs.iter().filter(java).filter(workers) {
            let found = ask.links(w.pid);
            let found = found.iter().filter_map(peer);
            reached.extend(found.filter(|&i| kind(i) == Some(Kind::Kotlin)));
        }
    }
    let strangers = |i: usize| {
        let mut served = ends.iter().filter(|e| *e.1 == i).filter_map(|e| peer(e.0));
        served.any(|j| !reached.contains(&j))
    };
    let of = |&i: &usize| {
        let (p, kind) = daemons.get(i)?;
        let mut pids = descendants(p.pid, &children);
        pids.retain(|pid| tree.binary_search(pid).is_err());
        Some(Linked {
            kind: *kind,
            pid: p.pid,
            pids,
            shared: strangers(i),
        })
    };
    reached.iter().filter_map(of).collect()
}

/// The daemons of the user `uid` in `procs` that nobody works with: no process outside a daemon is
/// connected to one of its own, nor, for a Kotlin daemon, to that of a Gradle daemon it serves. Each
/// comes with its processes, sorted, as [`linked`] tells them.
pub fn idle(procs: &[ProcEntry], uid: u32, ask: &mut dyn Ask) -> Vec<Linked> {
    let java = procs.iter().filter(|p| name(p) == PROGRAM);
    let daemons: Vec<(&ProcEntry, Kind)> = java
        .filter(|p| of_user(p, uid))
        .filter_map(|p| Some((p, ask.kind(p)?)))
        .collect();
    let mut children = children(procs);
    let known = |pid: &i32| daemons.iter().any(|(p, _)| p.pid == *pid);
    children
        .values_mut()
        .for_each(|c| c.retain(|pid| !known(pid)));
    // Whose end of a connection each pair of ports is, and with every daemon its own ends.
    let mut whose = HashMap::new();
    let mut all = Vec::new();
    for (i, (p, kind)) in daemons.iter().enumerate() {
        let pids = descendants(p.pid, &children);
        let ends: Vec<(u16, u16)> = pids.iter().flat_map(|&pid| ask.links(pid)).collect();
        whose.extend(ends.iter().map(|&end| (end, i)));
        all.push((*kind, p.pid, pids, ends));
    }
    let peer = |&(own, theirs): &(u16, u16)| whose.get(&(theirs, own)).copied();
    let client = |ends: &[(u16, u16)]| ends.iter().any(|end| peer(end).is_none());
    let builds: Vec<bool> = all
        .iter()
        .map(|(kind, .., ends)| *kind == Kind::Gradle && client(ends))
        .collect();
    let serves = |ends: &[(u16, u16)]| {
        let mut peers = ends.iter().filter_map(peer);
        peers.any(|i| builds.get(i) == Some(&true))
    };
    let idle = all
        .into_iter()
        .filter(|(kind, _, _, ends)| !client(ends) && (*kind == Kind::Gradle || !serves(ends)));
    let of = |(kind, pid, pids, _)| Linked {
        kind,
        pid,
        pids,
        shared: false,
    };
    idle.map(of).collect()
}

/// Whether `p` runs as the user `uid`.
#[cfg(target_os = "macos")]
fn of_user(p: &ProcEntry, uid: u32) -> bool {
    p.uid == uid
}

/// Linux's listing names no user, and no connection is read there.
#[cfg(not(target_os = "macos"))]
fn of_user(_: &ProcEntry, _: u32) -> bool {
    false
}

/// Whether both processes run as one user.
#[cfg(target_os = "macos")]
fn same_user(a: &ProcEntry, b: &ProcEntry) -> bool {
    a.uid == b.uid
}

/// Linux's listing names no user, and no connection is read there.
#[cfg(not(target_os = "macos"))]
fn same_user(_: &ProcEntry, _: &ProcEntry) -> bool {
    true
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// The processes of the table under test: pid, parent, program, user, main class's kind, and
    /// connections as (own port, peer's).
    type Row = (
        i32,
        i32,
        &'static [u8],
        u32,
        Option<Kind>,
        &'static [(u16, u16)],
    );

    const ME: u32 = 501;
    const G: Option<Kind> = Some(Kind::Gradle);
    const K: Option<Kind> = Some(Kind::Kotlin);

    /// Two builds: the run's (client 11 under 10, daemon 20 with worker 21) and another's (client 31,
    /// daemon 40). Both daemons compile with Kotlin's 50, which 20 started and which calls each back on
    /// a port of its own; 51 is an idle Kotlin daemon 20 started too; 60 is a language server connected
    /// to the run's Gradle daemon.
    const TABLE: [Row; 11] = [
        (1, 0, b"launchd", 0, None, &[]),
        (10, 1, b"bash", ME, None, &[]),
        (11, 10, b"java", ME, None, &[(1100, 2000)]),
        (
            20,
            1,
            b"java",
            ME,
            G,
            &[(2000, 1100), (2050, 5000), (2060, 5060), (2070, 6000)],
        ),
        (21, 20, b"java", ME, None, &[(2100, 5000)]),
        (31, 1, b"java", ME, None, &[(3100, 4000)]),
        (40, 1, b"java", ME, G, &[(4000, 3100), (4050, 5000)]),
        (41, 40, b"java", ME, None, &[]),
        (
            50,
            20,
            b"java",
            ME,
            K,
            &[(5000, 2050), (5000, 2100), (5060, 2060), (5000, 4050)],
        ),
        (51, 20, b"java", ME, K, &[]),
        (60, 1, b"java", ME, None, &[(6000, 2070)]),
    ];

    struct Table {
        rows: Vec<Row>,
        asked: Vec<i32>,
    }

    impl Ask for Table {
        fn kind(&mut self, p: &ProcEntry) -> Option<Kind> {
            self.asked.push(p.pid);
            self.rows.iter().find(|r| r.0 == p.pid).and_then(|r| r.4)
        }

        fn links(&mut self, pid: i32) -> Vec<(u16, u16)> {
            self.asked.push(pid);
            let row = self.rows.iter().find(|r| r.0 == pid);
            row.map(|r| r.5.to_vec()).unwrap_or_default()
        }
    }

    fn entry(&(pid, ppid, program, user, ..): &Row) -> ProcEntry {
        let mut name = [0; 32];
        name[..program.len()].copy_from_slice(program);
        ProcEntry {
            pid,
            ppid,
            uid: user,
            start_ns: 0,
            ended: false,
            name,
            name_len: u8::try_from(program.len()).unwrap(),
        }
    }

    /// What is found for `tree` once `edit` changed the table, and the pids asked about.
    fn found(tree: &[i32], edit: impl FnOnce(&mut Vec<Row>)) -> (Vec<Linked>, Vec<i32>) {
        let mut rows = TABLE.to_vec();
        edit(&mut rows);
        let procs: Vec<_> = rows.iter().map(entry).collect();
        let mut t = Table {
            rows,
            asked: Vec::new(),
        };
        (linked(&procs, tree, &mut t), t.asked)
    }

    fn row(rows: &mut [Row], pid: i32) -> &mut Row {
        rows.iter_mut().find(|r| r.0 == pid).unwrap()
    }

    fn daemon(kind: Kind, pids: &[i32], shared: bool) -> Linked {
        let (pid, pids) = (pids[0], pids.to_vec());
        Linked {
            kind,
            pid,
            pids,
            shared,
        }
    }

    /// The run has its Gradle daemon with its worker, and the Kotlin daemon behind it, which the other
    /// build shares; the other build's daemon, the idle one and the language server are not its. Once
    /// the other build's daemon is gone the Kotlin daemon is shared with nobody. Mutations: follow a
    /// Kotlin daemon's connections, and 40 joins; count a Java process of no known kind, and 60 does;
    /// leave out what is below a daemon, and 21 is missing; go below a daemon into another one, and
    /// 50 counts twice and 51 once.
    #[test]
    fn a_build_has_its_gradle_daemon_and_the_kotlin_one_behind_it() {
        let gradle = daemon(Kind::Gradle, &[20, 21], false);
        let both = found(&[10, 11], |_| {}).0;
        assert_eq!(both, [gradle.clone(), daemon(Kind::Kotlin, &[50], true)]);
        let alone = found(&[10, 11], |rows| rows.retain(|r| r.0 < 31 || r.0 > 41)).0;
        assert_eq!(alone, [gradle, daemon(Kind::Kotlin, &[50], false)]);
    }

    /// A Kotlin daemon only a daemon's worker is connected to is found through it. Mutation: read the
    /// Gradle daemon's own connections alone.
    #[test]
    fn a_workers_connection_counts() {
        let (got, _) = found(&[10, 11], |rows| {
            row(rows, 20).5 = &[(2000, 1100)];
            row(rows, 50).5 = &[(5000, 2100)];
        });
        assert_eq!(got.iter().map(|l| l.pid).collect::<Vec<_>>(), [20, 50]);
    }

    /// Without a Java process in the tree nothing is asked, and so it is without a connection: a
    /// daemon that waits for work is nobody's. A daemon of another user is none. Mutations: ask
    /// before looking for a client (the first row asks); drop the user test (the last finds 20).
    #[test]
    fn who_is_not_found() {
        assert_eq!(found(&[10], |_| {}), (vec![], vec![]));
        let (got, _) = found(&[10, 11], |rows| row(rows, 11).5 = &[]);
        assert_eq!(got, []);
        let (got, _) = found(&[10, 11], |rows| row(rows, 20).3 = 502);
        assert_eq!(got, []);
    }

    /// A daemon above the command, a build that runs one from a task of its own, lends it nothing of
    /// the command's own tree. Mutation: keep the tree's processes in the daemon's.
    #[test]
    fn the_commands_own_processes_are_not_the_daemons() {
        let (got, _) = found(&[10, 11], |rows| row(rows, 10).1 = 20);
        assert_eq!(got[0], daemon(Kind::Gradle, &[20, 21], false));
    }

    /// A daemon is idle when nobody is connected to it but its own processes and other daemons; a
    /// Kotlin daemon also only while no Gradle daemon it serves works for someone. Mutations: count a
    /// worker's connection to its own daemon as a client's, and 20 is none; ask only the Kotlin
    /// daemon's own peers, and 50 is idle beside a build; drop the user test, and 40 counts.
    #[test]
    fn who_is_idle() {
        let idle = |edit: &dyn Fn(&mut Vec<Row>)| {
            let mut rows = TABLE.to_vec();
            edit(&mut rows);
            let procs: Vec<_> = rows.iter().map(entry).collect();
            let asked = Vec::new();
            let got = idle(&procs, ME, &mut Table { rows, asked });
            got.into_iter().map(|d| (d.pid, d.pids)).collect::<Vec<_>>()
        };
        // Both builds go on: only the Kotlin daemon without a connection is idle.
        assert_eq!(idle(&|_| {}), [(51, vec![51])]);
        // The run's build is over, its worker still connected to its daemon; the other one goes on.
        let over = |rows: &mut Vec<Row>| {
            rows.retain(|r| ![11, 60].contains(&r.0));
            row(rows, 20).5 = &[(2050, 5000), (2060, 5060), (2080, 2180)];
            row(rows, 21).5 = &[(2100, 5000), (2180, 2080)];
        };
        assert_eq!(idle(&over), [(20, vec![20, 21]), (51, vec![51])]);
        // Then that one is over too.
        let both = |rows: &mut Vec<Row>| {
            over(rows);
            rows.retain(|r| r.0 != 31);
            row(rows, 40).5 = &[(4050, 5000)];
        };
        assert_eq!(idle(&both).len(), 4);
        let anothers = |rows: &mut Vec<Row>| {
            both(rows);
            row(rows, 40).3 = 502;
            row(rows, 50).5 = &[(5000, 2050), (5000, 2100), (5060, 2060)];
        };
        let pids: Vec<i32> = idle(&anothers).iter().map(|d| d.0).collect();
        assert_eq!(pids, [20, 50, 51]);
    }

    #[test]
    fn kinds_stand_in_the_order_of_their_main_classes() {
        let named = |i: usize| MAIN_CLASSES[i].contains(Kind::at(i).unwrap().name());
        assert!(named(0) && named(1) && Kind::at(2).is_none());
    }
}
