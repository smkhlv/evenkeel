//! The command line: the commands, the options each one keeps, and their usage texts.

use std::ffi::{OsStr, OsString};
use std::time::Duration;

use evenkeel_core::engine::cancel::TicketRef;
use evenkeel_core::engine::order::Place;
use evenkeel_core::needs::LOCK_WANT;
use evenkeel_core::spec::{
    HoldName, Label, LabelError, Locks, MAX_LABEL_BYTES, Mib, TicketId, parse_digits, parse_size,
};
use evenkeel_core::wire::names::TicketName;
use lexopt::Arg::{Long, Short, Value};

use crate::text::escaped;

/// One invocation, parsed.
pub enum Command {
    Run(RunOpts),
    Status(StatusOpts),
    Cancel(TicketRef),
    Start(TicketRef),
    Move(MoveOpts),
    Quiet(Mark),
    NoStop(Mark),
    Trim(TrimOpts),
    Stop(HoldName),
    Watch(WatchTo),
    Memory(MemoryOpts),
    /// `--shadow`'s or the queue's; none prints it.
    Mode(Option<RunMode>),
    Doctor(DoctorOpts),
    /// `--apply` given.
    Setup(bool),
    /// `--try`'s command line.
    Hook(Option<String>),
    Mcp,
    /// What a run with these options could expect, and whether `--json` was given.
    Estimate(RunOpts, bool),
    Runs(RunsOpts),
    /// `--json` given.
    Free(bool),
    Stats(StatsOpts),
    Report(ReportOpts),
    /// `--json` given.
    Replay(bool),
    Learn {
        compare: bool,
        json: bool,
    },
    Version,
    /// Help on stdout: a command's usage, or with `None` the list of commands.
    Help(Option<&'static str>),
}

/// The options of `run`, and its command.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunOpts {
    /// `--restart`: yes is `Some(true)`, no `Some(false)`, not given `None`.
    pub restart: Option<bool>,
    /// `--shadow`: start at once and record what the queue would have decided.
    pub shadow: bool,
    /// `--queued`: how long the request waited in another queue.
    pub queued: Option<Duration>,
    pub mem: Option<Mib>,
    /// `--label`; an empty one is not given, and the run names itself.
    pub label: Option<Label>,
    /// Every `--lock`.
    pub locks: Locks,
    /// `--timeout`; 0 is no limit, as not given.
    pub timeout: Option<Duration>,
    pub on_timeout: OnTimeout,
    pub no_wait: bool,
    pub strict: bool,
    /// The command and its arguments, as given.
    pub argv: Vec<OsString>,
}

/// Who decides when this machine's runs start: the queue, or in shadow nobody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunMode {
    Shadow,
    Decide,
}

impl RunMode {
    pub fn name(self) -> &'static str {
        match self {
            RunMode::Shadow => "shadow",
            RunMode::Decide => "decide",
        }
    }
}

/// What a run does when its `--timeout` passes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum OnTimeout {
    #[default]
    Fail,
    Run,
}

/// `runs`: the latest `last` runs, of one label alone when it is given.
#[derive(Debug, PartialEq)]
pub struct RunsOpts {
    pub label: Option<Label>,
    pub last: u32,
    pub json: bool,
}

#[derive(Debug, Default, PartialEq)]
pub struct StatusOpts {
    pub json: bool,
    pub docker: bool,
}

pub struct MoveOpts {
    pub ticket: TicketRef,
    pub place: Place,
}

/// `quiet` or `no-stop` on the job a ticket or hold id names; `off` removes the mark.
#[derive(Debug, PartialEq)]
pub struct Mark {
    pub id: TicketId,
    pub off: bool,
}

#[derive(Debug, PartialEq)]
pub struct TrimOpts {
    pub hold: HoldName,
    pub to: Option<Mib>,
}

/// The watchdog's mode on this machine, or `Config` to follow the configuration's again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WatchTo {
    Observe,
    Enforce,
    Config,
}

/// `memory`: the reserve to set, a whole percent of the machine's memory; none prints it.
#[derive(Debug, Default, PartialEq)]
pub struct MemoryOpts {
    pub reserve_pct: Option<u8>,
}

#[derive(Debug, Default, PartialEq)]
pub struct DoctorOpts {
    pub clear: bool,
    pub reset: bool,
}

#[derive(Debug, Default, PartialEq)]
pub struct StatsOpts {
    /// `--label`; an empty one is not given, and every label is shown.
    pub label: Option<Label>,
    pub json: bool,
    pub fit: bool,
}

#[derive(Debug, PartialEq)]
pub struct ReportOpts {
    pub days: u32,
    pub json: bool,
}

/// A command line that cannot be run: what is wrong (none when nothing was given) and the usage
/// of the command it was for. It exits 64.
#[derive(Debug)]
pub struct UsageError {
    pub msg: Option<String>,
    pub usage: &'static str,
}

impl UsageError {
    /// What stderr shows: `evenkeel: <msg>`, then the usage.
    pub fn text(&self) -> String {
        match &self.msg {
            Some(msg) => format!("evenkeel: {msg}\n{}", self.usage),
            None => self.usage.to_owned(),
        }
    }
}

pub const USAGE: &str =
    "evenkeel: a memory-aware queue for the heavy commands coding agents run in parallel

usage: evenkeel <command> [arguments]

commands:
  run      run a command inside the budget
  setup    say how coding agents get to know evenkeel, and with --apply install its plugin
  hook     put heavy commands into the queue for the hook of a coding agent
  mcp      answer a coding agent's questions over the Model Context Protocol
  status   show the budget, its holders and its queue
  estimate say how long a command takes and when it would start, and run nothing
  runs     show the latest runs, and why the slow ones were slow
  free     show what holds memory and could give it back, and stop nothing
  cancel   cancel a waiting request
  start    start a waiting request now, out of turn
  move     change a waiting request's place in the queue
  quiet    let no other job start while this one runs
  no-stop  never let the watchdog stop this job
  trim     lower a running job's reservation to what it uses
  stop     stop a running job by its hold id (SIGTERM to its run)
  watch    switch the watchdog between observe and enforce on this machine
  memory   set how much memory admission keeps free on this machine
  mode     switch this machine between deciding and only recording
  doctor   check the state directory and the configuration
  stats    show what each label's recent runs used
  report   summarize the runs, waits and memory stops of the last days
  replay   show what other rules of the queue would have made of the recorded runs
  learn    learn from the recorded runs, and say how well a run can be foretold
  version  print the version and the protocol formats implemented";

pub const RUN_USAGE: &str =
    "usage: evenkeel run [--label L] [--lock NAME]... [--mem SIZE] [--restart=yes|no] [--shadow]
       [--queued D] [--timeout D] [--on-timeout run|fail] [--no-wait] [--strict] -- COMMAND...";

/// What `run --help` prints: the synopsis, then each option with its default.
pub const RUN_HELP: &str =
    "usage: evenkeel run [--label L] [--lock NAME]... [--mem SIZE] [--restart=yes|no] [--shadow]
       [--queued D] [--timeout D] [--on-timeout run|fail] [--no-wait] [--strict] -- COMMAND...

Runs COMMAND once the queue lets it start: with a slot free, or under the memory rule once the
memory it needs is.

  --label L             a name for the request, shown by status and kept in the run log, so
                        never a secret; it names the request's entry in needs.toml (default
                        the command's shape and its repository, such as \"go test@proj\")
  --lock NAME           something only one command may use at a time, such as phone, simulator or
                        stack: the run waits until no other run holds it, and others may pass it
                        meanwhile; it can be given several times
  --mem SIZE            memory the command needs, such as 3G or 768M, more than 0. Without it
                        the run takes the label's entry in needs.toml, beside the
                        configuration, else what the label's last 20 runs needed, else 1M
                        for a command named docker, docker-compose or podman, else the
                        smaller of 4G and a quarter of the machine's memory
  --restart=yes|no      what evenkeel may do when memory runs short (default no: nothing, the
                        command is never stopped). yes: it may kill the command and run it
                        again from scratch, so only for one that is safe to kill at any moment
                        (tests, builds, linters, type checks), never for one that changes the
                        world outside its own output. A label marked restart in needs.toml is
                        as with yes; one marked no_restart, and a command named docker,
                        docker-compose or podman, is never stopped, whatever this says
  --shadow              start at once and only record what the queue would have decided, as
                        every run does after `evenkeel mode shadow`
  --queued D            how long the request already waited in another queue, for the record
  --timeout D           stop waiting after D from the start, restarts included, for example 90s
                        or 10m (default 0, no limit)
  --on-timeout run|fail when --timeout passes: fail refuses, run runs the command outside the
                        budget (default fail)
  --no-wait             refuse unless the request is admitted at once
  --strict              refuse instead of running unbudgeted when the state directory or the
                        configuration cannot be used";

const STATUS_USAGE: &str = "usage: evenkeel status [--json] [--docker]

--docker reads Docker Desktop's VM and its running containers from the Docker socket.";

const CANCEL_USAGE: &str = "usage: evenkeel cancel <ticket-id>
       evenkeel cancel --label LABEL";

const START_USAGE: &str = "usage: evenkeel start <ticket-id>

Starts a waiting job now, ahead of the queue, whatever memory is free. Its full
need still counts, so other jobs wait until memory frees up; if memory runs out,
the watchdog may stop it as it would any job that queued when it did.";

pub const MOVE_USAGE: &str =
    "usage: evenkeel move <ticket-id> --first | --last | --before <ticket-id> | --after <ticket-id>
       evenkeel move --label LABEL --first | --last | --before <ticket-id> | --after <ticket-id>

Changes a waiting ticket's place in the queue without ending its run: --first and --last put it
ahead of or behind every ticket waiting now, --before and --after next to another one. Tickets
that arrive later queue behind it as usual.";

const QUIET_USAGE: &str = "usage: evenkeel quiet <id> [--off]

Marks a waiting or running job, by the id evenkeel status shows: while it runs,
no other job starts; jobs already running go on. A waiting job keeps its place
and acts once it starts. The window ends when the job ends, however it ends, or
with --off.";

const NO_STOP_USAGE: &str = "usage: evenkeel no-stop <id> [--off]

Marks a waiting or running job, by the id evenkeel status shows, so that the
watchdog never stops it; a round stops another job instead, or none.";

const TRIM_USAGE: &str = "usage: evenkeel trim <hold-id> [--to SIZE]

Asks a running job's evenkeel run to lower the job's reservation to what its
command uses, and to follow it from then on, up to what it asked for; with --to
(such as 6G or 6144M, at most what it asked for), to keep at least SIZE. A later
--to replaces it and may raise the reservation again. The id is the one evenkeel
status shows on the hold's line.";

const STOP_USAGE: &str = "usage: evenkeel stop <hold-id>";

const WATCH_USAGE: &str = "usage: evenkeel watch observe | enforce
       evenkeel watch config";

const MEMORY_USAGE: &str = "usage: evenkeel memory [<N>%]

Keeps N % of this machine's memory free for your own work, until set again: N is
a whole number from 0 (the default: evenkeel may use all of it) to 100 (nothing
new starts while the free memory can be read). Without N, prints the reserve and
what everything outside evenkeel uses. A running job is never stopped for it; new
ones wait.";

const MODE_USAGE: &str = "usage: evenkeel mode [shadow | decide]

Without an argument prints the mode, one word.

  shadow  every run starts at once, whatever the machine does, and evenkeel records
          what the queue would have decided
  decide  the queue decides when a run starts (the default)";

const DOCTOR_USAGE: &str = "usage: evenkeel doctor [--clear] [--reset]

Checks the state directory and the configuration, then reports the coding agents.

  --clear  remove the degraded record, after which runs use the budget again
  --reset  recreate the state directory as this format, when nothing in it is live";

const SETUP_USAGE: &str = "usage: evenkeel setup [--apply]

Says how the coding agents of this machine get to know evenkeel, and changes nothing: where
the plugin for Claude Code would go and which commands install it, a paragraph for the
instructions file of any other agent, and the command of the MCP server.

  --apply  write the plugin (a hook, the MCP server, three skills), which this program
           carries, run the two commands that install it, and then doctor. It may be
           repeated, as after an update";

const HOOK_USAGE: &str = "usage: evenkeel hook [--try COMMAND]

Reads on stdin what a coding agent's hook says of the shell command it is about to
run, and answers with the same command, `evenkeel run --` put before each heavy
program in it. It answers nothing for a command with none, or one it does not
understand. The hook of Claude Code calls it (see setup).

  --try  print how COMMAND would run instead

[hook] in config.toml lists commands of your own by their first words, such as
heavy = [\"just ci\"] and light = [\"cargo check\"]. EVENKEEL_HOOK=off before a
command keeps it out of the queue.";

const MCP_USAGE: &str = "usage: evenkeel mcp

Answers a coding agent over stdin and stdout, a JSON-RPC message a line, until
stdin ends. Its tools are status, estimate, runs and free: each only reads.";

const ESTIMATE_USAGE: &str =
    "usage: evenkeel estimate [--label L] [--lock NAME]... [--mem SIZE] [--json] -- COMMAND...

Says how long COMMAND takes and how much memory it reaches, going by its past
runs, whether it takes a slot, and when it would start if it were run now. It
runs nothing. The options are run's.";

const RUNS_USAGE: &str = "usage: evenkeel runs [--label L] [--last N] [--json]

Shows the last N recorded runs (default 10), the newest first: how long each ran
and waited, its exit status and its memory. A run is slow when it took three times
as long as the middle one of the last ten like it, and two minutes more; it says
why: more to do, heavy runs or other programs beside it, or a machine short of
memory.";

const FREE_USAGE: &str = "usage: evenkeel free [--json]

Lists what holds memory and could give it back: build daemons nobody works with,
booted simulators, and the largest programs, with how to stop each. It stops
nothing.";

const STATS_USAGE: &str = "usage: evenkeel stats [--label LABEL] [--json] | --fit

Shows, per label, the window of its last 20 counted runs in the run log, the
need run learns from it, and the label's entry in needs.toml.

  --fit  instead, how many runs of each of the five heaviest well-known commands
         have room to start at once with Evenkeel idle: a block to share, with no
         label in it";

const REPORT_USAGE: &str = "usage: evenkeel report [--days N] [--json]

Summarizes the run log's last N days (default 7): runs, waits, memory stops and
the heaviest labels. It does not measure what the runs would have done without
evenkeel.";

const REPLAY_USAGE: &str = "usage: evenkeel replay [--json]

Plays the recorded runs again under other rules of the queue: one, two and three
slots, the options guard and small, and the memory rule. For each it shows how
long the result of a long run took and how long a short run waited. How much runs
slow each other comes from the records too. It changes nothing.";

const LEARN_USAGE: &str = "usage: evenkeel learn [--compare] [--json]

Learns now from the recorded runs how long a command will take and whether it is
light, which a run otherwise does by itself every twenty runs or so, and says how
well that went on runs it had not seen. With --compare it tries each model on the
same runs, with what history alone says beside them, and changes nothing.";

const VERSION_USAGE: &str = "usage: evenkeel version

Prints the version and the protocol formats this evenkeel implements.";

/// What `--timeout` wants, and what `--mem` wants.
const NEVER: &str = "want a duration of 0 or more (0 means no limit)";
const MEM: &str = "want a size of more than 0, such as 3G or 768M";
/// The longest `report --days`, so that the window's start stays a valid time.
const MAX_REPORT_DAYS: u32 = 36500;

/// Parses the arguments after the program's name: `--name value`, `--name=value`, a boolean bare,
/// `--` ending the options, and for `run` the options ending at its command's first word.
pub fn parse(args: impl Iterator<Item = OsString>) -> Result<Command, UsageError> {
    let p = lexopt::Parser::from_args(args);
    let mut a = Args { p, usage: USAGE };
    match command(&mut a) {
        Ok(c) => Ok(c),
        Err(Stop::Help(usage)) => Ok(Command::Help(usage)),
        Err(Stop::Usage(e)) => Err(e),
    }
}

fn command(a: &mut Args) -> Result<Command, Stop> {
    let name = match a.p.next().map_err(|e| library(&e, USAGE))? {
        Some(Value(name)) => name,
        Some(Long("help") | Short('h')) => return Err(Stop::Help(None)),
        Some(Long("version")) => "version".into(),
        Some(Long(other)) => format!("--{other}").into(),
        Some(Short(other)) => format!("-{other}").into(),
        None => return Err(stop(None, USAGE)),
    };
    let bad_move =
        "move takes a ticket id or --label, and one of --first, --last, --before, --after";
    let bad_stop = "stop takes one hold id (the id evenkeel status shows on a hold's line)";
    Ok(match name.to_str().unwrap_or_default() {
        "run" => {
            let spec =
                "restart= mem= label= lock= shadow queued= timeout= on-timeout= no-wait strict";
            let g = a.given(RUN_USAGE, spec, true)?;
            if g.operands.is_empty() {
                return Err(a.fail("no command given"));
            }
            Command::Run(RunOpts {
                restart: a.convert(&g, "restart", yes_no, "want yes or no")?,
                shadow: g.flag("shadow"),
                queued: a.convert(&g, "queued", parse_duration, "want a duration, such as 90s")?,
                mem: a.convert(&g, "mem", size, MEM)?,
                label: a.label(&g)?.filter(|l| !l.as_bytes().is_empty()),
                locks: a.locks(&g)?,
                timeout: a
                    .convert(&g, "timeout", parse_duration, NEVER)?
                    .filter(|d| !d.is_zero()),
                on_timeout: a
                    .convert(&g, "on-timeout", on_timeout, "want run or fail")?
                    .unwrap_or_default(),
                no_wait: g.flag("no-wait"),
                strict: g.flag("strict"),
                argv: g.operands,
            })
        }
        "status" => {
            let g = a.given(STATUS_USAGE, "json docker", false)?;
            a.none(&g, "status: unexpected arguments")?;
            let (json, docker) = (g.flag("json"), g.flag("docker"));
            Command::Status(StatusOpts { json, docker })
        }
        "cancel" => {
            let g = a.given(CANCEL_USAGE, "label=", false)?;
            Command::Cancel(a.ticket_ref(&g, "cancel takes a ticket id or --label")?)
        }
        "start" => {
            let g = a.given(START_USAGE, "", false)?;
            let id = a.one(&g, "start takes a ticket id")?;
            Command::Start(TicketRef::Id(a.ticket(id, "a ticket id")?))
        }
        "move" => {
            let g = a.given(MOVE_USAGE, "label= first last before= after=", false)?;
            let places: Vec<_> = g.options.iter().filter(|(n, _)| *n != "label").collect();
            let place = match places.as_slice() {
                [(n, v)] => match n.as_str() {
                    "first" => Place::First,
                    "last" => Place::Last,
                    "before" => Place::Before(a.ticket(v, "a ticket id")?),
                    _ => Place::After(a.ticket(v, "a ticket id")?),
                },
                _ => return Err(a.fail(bad_move)),
            };
            let ticket = a.ticket_ref(&g, bad_move)?;
            Command::Move(MoveOpts { ticket, place })
        }
        "quiet" => Command::Quiet(a.mark(QUIET_USAGE, "quiet takes one ticket or hold id")?),
        "no-stop" => Command::NoStop(a.mark(NO_STOP_USAGE, "no-stop takes one ticket or hold id")?),
        "trim" => {
            let g = a.given(TRIM_USAGE, "to=", false)?;
            let hold = a.hold(a.one(&g, "trim takes one hold id")?)?;
            let want = "want a size of more than 0, such as 6G or 6144M";
            let to = a.convert(&g, "to", size, want)?;
            Command::Trim(TrimOpts { hold, to })
        }
        "stop" => {
            let g = a.given(STOP_USAGE, "", false)?;
            Command::Stop(a.hold(a.one(&g, bad_stop)?)?)
        }
        "watch" => {
            let g = a.given(WATCH_USAGE, "", false)?;
            let bad = "watch takes observe, enforce or config";
            match a.one(&g, bad)?.as_encoded_bytes() {
                b"observe" => Command::Watch(WatchTo::Observe),
                b"enforce" => Command::Watch(WatchTo::Enforce),
                b"config" => Command::Watch(WatchTo::Config),
                _ => return Err(a.fail(bad)),
            }
        }
        "memory" => {
            let g = a.given(MEMORY_USAGE, "", false)?;
            let bad = "memory takes a whole percent from 0% to 100%, such as 20%";
            let reserve_pct = match g.operands.as_slice() {
                [] => None,
                [v] => Some(percent(v).ok_or_else(|| a.fail(bad))?),
                _ => return Err(a.fail(bad)),
            };
            Command::Memory(MemoryOpts { reserve_pct })
        }
        "mode" => {
            let g = a.given(MODE_USAGE, "", false)?;
            let modes = [RunMode::Shadow, RunMode::Decide];
            let named = |v: &OsString| modes.into_iter().find(|m| *v == *m.name());
            match g.operands.as_slice() {
                [] => Command::Mode(None),
                [v] if named(v).is_some() => Command::Mode(named(v)),
                _ => return Err(a.fail("mode takes shadow or decide")),
            }
        }
        "doctor" => {
            let g = a.given(DOCTOR_USAGE, "clear reset", false)?;
            a.none(&g, "doctor: unexpected arguments")?;
            let (clear, reset) = (g.flag("clear"), g.flag("reset"));
            Command::Doctor(DoctorOpts { clear, reset })
        }
        "setup" => {
            let g = a.given(SETUP_USAGE, "apply", false)?;
            a.none(&g, "setup: unexpected arguments")?;
            Command::Setup(g.flag("apply"))
        }
        "hook" => {
            let g = a.given(HOOK_USAGE, "try=", false)?;
            a.none(&g, "hook: unexpected arguments")?;
            let line = |t: &OsStr| t.to_str().map(str::to_owned);
            Command::Hook(a.convert(&g, "try", line, "want a command line")?)
        }
        "mcp" => {
            let g = a.given(MCP_USAGE, "", false)?;
            a.none(&g, "mcp takes no arguments")?;
            Command::Mcp
        }
        "estimate" => {
            let g = a.given(ESTIMATE_USAGE, "label= lock= mem= json", true)?;
            if g.operands.is_empty() {
                return Err(a.fail("no command given"));
            }
            let opts = RunOpts {
                mem: a.convert(&g, "mem", size, MEM)?,
                label: a.label(&g)?.filter(|l| !l.as_bytes().is_empty()),
                locks: a.locks(&g)?,
                argv: g.operands.clone(),
                ..RunOpts::default()
            };
            Command::Estimate(opts, g.flag("json"))
        }
        "runs" => {
            let g = a.given(RUNS_USAGE, "label= last= json", false)?;
            a.none(&g, "runs: unexpected arguments")?;
            let last = a.convert(&g, "last", last, "want 1 to 100000")?;
            Command::Runs(RunsOpts {
                label: a.label(&g)?.filter(|l| !l.as_bytes().is_empty()),
                last: last.unwrap_or(10),
                json: g.flag("json"),
            })
        }
        "free" => {
            let g = a.given(FREE_USAGE, "json", false)?;
            a.none(&g, "free: unexpected arguments")?;
            Command::Free(g.flag("json"))
        }
        "stats" => {
            let g = a.given(STATS_USAGE, "label= json fit", false)?;
            a.none(&g, "stats: unexpected arguments")?;
            let label = a.label(&g)?.filter(|l| !l.as_bytes().is_empty());
            let (json, fit) = (g.flag("json"), g.flag("fit"));
            if fit && (json || label.is_some()) {
                return Err(a.fail("--fit goes with no other option"));
            }
            Command::Stats(StatsOpts { label, json, fit })
        }
        "report" => {
            let g = a.given(REPORT_USAGE, "days= json", false)?;
            a.none(&g, "report: unexpected arguments")?;
            let days = a.convert(&g, "days", days, "want 1 to 36500")?;
            let (days, json) = (days.unwrap_or(7), g.flag("json"));
            Command::Report(ReportOpts { days, json })
        }
        "replay" => {
            let g = a.given(REPLAY_USAGE, "json", false)?;
            a.none(&g, "replay: unexpected arguments")?;
            Command::Replay(g.flag("json"))
        }
        "learn" => {
            let g = a.given(LEARN_USAGE, "compare json", false)?;
            a.none(&g, "learn: unexpected arguments")?;
            let (compare, json) = (g.flag("compare"), g.flag("json"));
            Command::Learn { compare, json }
        }
        "version" => {
            let g = a.given(VERSION_USAGE, "", false)?;
            a.none(&g, "version takes no arguments")?;
            Command::Version
        }
        "help" => Command::Help(None),
        _ => return Err(a.fail(format!("unknown command \"{}\"", shown(&name)))),
    })
}

/// Why a parse ends before its command is whole.
enum Stop {
    Help(Option<&'static str>),
    Usage(UsageError),
}

struct Args {
    p: lexopt::Parser,
    /// The usage of the command being parsed.
    usage: &'static str,
}

/// The options a command was given, in order, a boolean's with an empty value, and its operands.
#[derive(Default)]
struct Given {
    options: Vec<(String, OsString)>,
    operands: Vec<OsString>,
}

impl Given {
    fn flag(&self, name: &str) -> bool {
        self.options.iter().any(|(n, _)| *n == name)
    }

    /// The value an option was given last.
    fn value(&self, name: &str) -> Option<&OsStr> {
        let last = self.options.iter().rfind(|(n, _)| *n == name);
        last.map(|(_, v)| v.as_os_str())
    }
}

impl Args {
    /// Reads a command's arguments: the long options `spec` names (`name=` takes a value), a help,
    /// and operands; with `first`, the first operand ends the options and the rest of the
    /// line is operands as given.
    fn given(&mut self, usage: &'static str, spec: &str, first: bool) -> Result<Given, Stop> {
        self.usage = usage;
        let lib = |e: lexopt::Error| library(&e, usage);
        let mut g = Given::default();
        while let Some(arg) = self.p.next().map_err(lib)? {
            match arg {
                Long("help") | Short('h') if usage == RUN_USAGE => {
                    return Err(Stop::Help(Some(RUN_HELP)));
                }
                Long("help") | Short('h') => return Err(Stop::Help(Some(usage))),
                Value(v) => {
                    g.operands.push(v);
                    if first {
                        g.operands.extend(self.p.raw_args().map_err(lib)?);
                        break;
                    }
                }
                Long(n) => {
                    let name = n.to_owned();
                    match spec
                        .split_whitespace()
                        .find(|s| s.trim_end_matches('=') == name)
                    {
                        Some(s) if s.ends_with('=') => {
                            g.options.push((name, self.p.value().map_err(lib)?))
                        }
                        Some(_) => g.options.push((name, OsString::new())),
                        None => return Err(lib(arg.unexpected())),
                    }
                }
                Short(_) => return Err(lib(arg.unexpected())),
            }
        }
        Ok(g)
    }

    fn fail(&self, msg: impl Into<String>) -> Stop {
        stop(Some(msg.into()), self.usage)
    }

    /// Every `--lock` given.
    fn locks(&self, g: &Given) -> Result<Locks, Stop> {
        let mut all = Locks::default();
        for (_, v) in g.options.iter().filter(|(n, _)| n == "lock") {
            let more = v.to_str().and_then(Locks::parse);
            all = (more.and_then(|more| all.and(more)))
                .ok_or_else(|| self.fail(format!("--lock {}: want {LOCK_WANT}", shown(v))))?;
        }
        Ok(all)
    }

    fn none(&self, g: &Given, msg: &str) -> Result<(), Stop> {
        match g.operands.is_empty() {
            true => Ok(()),
            false => Err(self.fail(msg)),
        }
    }

    fn one<'g>(&self, g: &'g Given, msg: &str) -> Result<&'g OsStr, Stop> {
        match g.operands.as_slice() {
            [one] => Ok(one),
            _ => Err(self.fail(msg)),
        }
    }

    /// An option's value through `parse`; a value it refuses is named with what is wanted.
    fn convert<T>(
        &self,
        g: &Given,
        name: &str,
        parse: impl Fn(&OsStr) -> Option<T>,
        want: &str,
    ) -> Result<Option<T>, Stop> {
        let check = |v| parse(v).ok_or_else(|| self.fail(format!("--{name} {}: {want}", shown(v))));
        g.value(name).map(check).transpose()
    }

    fn label(&self, g: &Given) -> Result<Option<Label>, Stop> {
        let Some(v) = g.value("label") else {
            return Ok(None);
        };
        match Label::new(v.as_encoded_bytes().to_vec()) {
            Ok(label) => Ok(Some(label)),
            Err(LabelError::TooLong(n)) => {
                Err(self.fail(format!("label is {n} bytes, at most {MAX_LABEL_BYTES}")))
            }
            Err(LabelError::NotUtf8) => Err(self.fail("label is not valid UTF-8")),
        }
    }

    /// A ticket's id, or the ticket part of a hold's, as `status` shows it.
    fn ticket(&self, v: &OsStr, what: &str) -> Result<TicketId, Stop> {
        let name = TicketName::parse(v.as_encoded_bytes());
        name.map(|n| n.id)
            .ok_or_else(|| self.not_id(v, what, "the id column of `evenkeel status`"))
    }

    fn hold(&self, v: &OsStr) -> Result<HoldName, Stop> {
        let column = "the id evenkeel status shows on a hold's line";
        HoldName::parse(v.as_encoded_bytes()).ok_or_else(|| self.not_id(v, "a hold id", column))
    }

    fn not_id(&self, v: &OsStr, what: &str, column: &str) -> Stop {
        self.fail(format!("\"{}\" is not {what} ({column})", shown(v)))
    }

    /// A ticket named by its id or by `--label`.
    fn ticket_ref(&self, g: &Given, wrong: &str) -> Result<TicketRef, Stop> {
        match (g.operands.as_slice(), self.label(g)?) {
            ([id], None) => Ok(TicketRef::Id(self.ticket(id, "a ticket id")?)),
            ([], Some(label)) => Ok(TicketRef::Label(label)),
            _ => Err(self.fail(wrong)),
        }
    }

    fn mark(&mut self, usage: &'static str, wrong: &str) -> Result<Mark, Stop> {
        let g = self.given(usage, "off", false)?;
        let id = self.ticket(self.one(&g, wrong)?, "a ticket or hold id")?;
        let off = g.flag("off");
        Ok(Mark { id, off })
    }
}

/// A library's error, escaped: it may quote what was typed.
fn library(e: &lexopt::Error, usage: &'static str) -> Stop {
    let msg = escaped(e.to_string());
    stop(Some(msg), usage)
}

fn stop(msg: Option<String>, usage: &'static str) -> Stop {
    Stop::Usage(UsageError { msg, usage })
}

/// A value from the command line, escaped for a message.
fn shown(v: &OsStr) -> String {
    escaped(v.as_encoded_bytes())
}

fn yes_no(v: &OsStr) -> Option<bool> {
    match v.as_encoded_bytes() {
        b"yes" => Some(true),
        b"no" => Some(false),
        _ => None,
    }
}

fn on_timeout(v: &OsStr) -> Option<OnTimeout> {
    match v.as_encoded_bytes() {
        b"run" => Some(OnTimeout::Run),
        b"fail" => Some(OnTimeout::Fail),
        _ => None,
    }
}

fn days(v: &OsStr) -> Option<u32> {
    parse_digits(v.as_encoded_bytes()).filter(|d| (1..=MAX_REPORT_DAYS).contains(d))
}

fn last(v: &OsStr) -> Option<u32> {
    parse_digits(v.as_encoded_bytes()).filter(|n| (1..=100_000).contains(n))
}

/// A whole percent from 0 to 100 written with its sign, such as `20%`.
fn percent(v: &OsStr) -> Option<u8> {
    let digits = v.as_encoded_bytes().strip_suffix(b"%")?;
    parse_digits(digits).and_then(|n| u8::try_from(n).ok().filter(|&n| n <= 100))
}

fn size(v: &OsStr) -> Option<Mib> {
    parse_size(v.as_encoded_bytes()).filter(|mib| mib.0 > 0)
}

/// A duration as the command line writes it: `0`, or one or more of a number with an optional
/// fraction of up to nine digits and a unit, `h`, `m`, `s` or `ms` (`90s`, `10m`, `1h30m`,
/// `1.5s`, and what Go's `Duration.String` prints for those units, such as `2.345s`). No sign,
/// and at most what 64 bits of signed nanoseconds hold.
pub fn parse_duration(s: &OsStr) -> Option<Duration> {
    let mut rest = s.as_encoded_bytes();
    if rest == b"0" {
        return Some(Duration::ZERO);
    }
    let mut total: u128 = 0;
    while !rest.is_empty() {
        let (whole, r) = leading_digits(rest)?;
        let (fraction, r) = match r.strip_prefix(b".") {
            Some(r) => leading_digits(r).filter(|(f, _)| f.len() <= 9)?,
            None => (&b""[..], r),
        };
        let (unit, r): (u128, _) = match r {
            [b'm', b's', r @ ..] => (1_000_000, r),
            [b'h', r @ ..] => (3_600_000_000_000, r),
            [b'm', r @ ..] => (60_000_000_000, r),
            [b's', r @ ..] => (1_000_000_000, r),
            _ => return None,
        };
        let scale = 10u128.pow(u32::try_from(fraction.len()).ok()?);
        let fraction = number(fraction)?.checked_mul(unit)? / scale;
        total = total.checked_add(number(whole)?.checked_mul(unit)?.checked_add(fraction)?)?;
        rest = r;
    }
    let nanos = u64::try_from(i64::try_from(total).ok()?).ok()?;
    (!s.is_empty()).then(|| Duration::from_nanos(nanos))
}

/// The leading ASCII digits, at least one, and what follows them.
fn leading_digits(s: &[u8]) -> Option<(&[u8], &[u8])> {
    let n = s.iter().take_while(|c| c.is_ascii_digit()).count();
    s.split_at_checked(n).filter(|(d, _)| !d.is_empty())
}

/// ASCII digits as a number; none is 0.
fn number(digits: &[u8]) -> Option<u128> {
    let next = |n: u128, d: &u8| {
        n.checked_mul(10)?
            .checked_add(u128::from(d.wrapping_sub(b'0')))
    };
    digits.iter().try_fold(0, next)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
pub mod tests {
    use super::*;
    use Command as C;

    const ID: &str = "00000000000000000001-0000000002-000003";
    const HOLD: &str = "00000000000000000004-0000000005-000006-build";

    /// Parses a line split at its spaces; `@` stands for a ticket id, `%` for a hold's and `ESC`
    /// for the escape character.
    fn p(line: &str) -> Result<Command, UsageError> {
        let word = |w: &str| {
            w.replace('@', ID)
                .replace('%', HOLD)
                .replace("ESC", "\x1b")
                .replace("SPACE", " ")
                .into()
        };
        parse(line.split(' ').filter(|w| !w.is_empty()).map(word))
    }

    /// The cases of a table, one `line => want` a line, each side trimmed.
    pub fn cases(table: &str) -> impl Iterator<Item = (&str, &str)> {
        table
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| {
                l.split_once("=>")
                    .map(|(l, w)| (l.trim(), w.trim()))
                    .unwrap()
            })
    }

    /// A command as one line.
    fn show(c: Command) -> String {
        let r = |t: TicketRef| match t {
            TicketRef::Id(id) => id.format(),
            TicketRef::Label(l) => format!("label={}", String::from_utf8_lossy(l.as_bytes())),
        };
        let text = match c {
            C::Cancel(t) => format!("cancel {}", r(t)),
            C::Start(t) => format!("start {}", r(t)),
            C::Move(MoveOpts { ticket, place }) => match place {
                Place::First => format!("move {} first", r(ticket)),
                Place::Last => format!("move {} last", r(ticket)),
                Place::Before(id) => format!("move {} before {}", r(ticket), id.format()),
                Place::After(id) => format!("move {} after {}", r(ticket), id.format()),
            },
            C::Quiet(m) => format!("quiet {} off={}", m.id.format(), m.off),
            C::NoStop(m) => format!("no-stop {} off={}", m.id.format(), m.off),
            C::Trim(t) => format!("trim {} {:?}", t.hold.format().unwrap(), t.to),
            C::Stop(h) => format!("stop {}", h.format().unwrap()),
            C::Watch(w) => format!("{w:?}"),
            C::Memory(o) => format!("{o:?}"),
            C::Mode(m) => format!("mode {m:?}"),
            C::Run(o) => format!("{o:?}"),
            C::Status(o) => format!("{o:?}"),
            C::Doctor(o) => format!("{o:?}"),
            C::Setup(apply) => format!("setup apply={apply}"),
            C::Hook(line) => format!("hook {line:?}"),
            C::Mcp => "mcp".to_owned(),
            C::Estimate(o, json) => format!(
                "estimate {:?} {:?} {:?} {:?} json={json}",
                o.label, o.locks, o.mem, o.argv
            ),
            C::Runs(o) => format!("{o:?}"),
            C::Free(json) => format!("free json={json}"),
            C::Stats(o) => format!("{o:?}"),
            C::Report(o) => format!("{o:?}"),
            C::Replay(json) => format!("replay json={json}"),
            C::Learn { compare, json } => format!("learn compare={compare} json={json}"),
            C::Version => "version".to_owned(),
            C::Help(h) => format!("help {:?}", h.and_then(|h| h.split(['\n', '[']).next())),
        };
        text.replace(ID, "@").replace(HOLD, "%")
    }

    /// Each kept option; a run's options ending at its command's first word, whatever follows;
    /// an option after a command's operand (`trim <id> --to SIZE`); `--` before an id; helps.
    /// Mutation: keep reading a run's options after its first word, and the `make` row reddens.
    #[test]
    fn commands() {
        for (line, want) in cases(COMMANDS) {
            assert_eq!(
                show(p(line).unwrap_or_else(|e| panic!("{}", e.text()))),
                want,
                "{line}"
            );
        }
        let Err(none) = p("") else {
            panic!("nothing parsed")
        };
        assert_eq!((none.text(), none.msg), (USAGE.to_owned(), None));
        assert!(matches!(p("run --help"), Ok(C::Help(Some(RUN_HELP)))));
    }

    const COMMANDS: &str = r#"
        run --restart=yes --mem 3G --label=a_b --lock stack --lock=phone --shadow --queued 1m2.5s --timeout 1h30m --on-timeout run --no-wait --strict -- make -j8 => RunOpts { restart: Some(true), shadow: true, queued: Some(62.5s), mem: Some(Mib(3072)), label: Some(Label([97, 95, 98])), locks: Locks(["phone", "stack"]), timeout: Some(5400s), on_timeout: Run, no_wait: true, strict: true, argv: ["make", "-j8"] }
        run --restart no --label= --timeout=0 --on-timeout=fail true => RunOpts { restart: Some(false), shadow: false, queued: None, mem: None, label: None, locks: Locks([]), timeout: None, on_timeout: Fail, no_wait: false, strict: false, argv: ["true"] }
        run --restart=yes --restart=no --mem 1G make --mem 2G -- --json => RunOpts { restart: Some(false), shadow: false, queued: None, mem: Some(Mib(1024)), label: None, locks: Locks([]), timeout: None, on_timeout: Fail, no_wait: false, strict: false, argv: ["make", "--mem", "2G", "--", "--json"] }
        run -- --strict => RunOpts { restart: None, shadow: false, queued: None, mem: None, label: None, locks: Locks([]), timeout: None, on_timeout: Fail, no_wait: false, strict: false, argv: ["--strict"] }
        status --json --docker => StatusOpts { json: true, docker: true }
        cancel -- @ => cancel @
        cancel --label b => cancel label=b
        start @ => start @
        move @ --first => move @ first
        move --label b --before @ => move label=b before @
        move @ --after=@ => move @ after @
        move @ --last => move @ last
        quiet % --off => quiet 00000000000000000004-0000000005-000006 off=true
        no-stop @ => no-stop @ off=false
        trim % --to 6G => trim % Some(Mib(6144))
        trim % => trim % None
        stop % => stop %
        watch observe => Observe
        watch enforce => Enforce
        watch config => Config
        memory => MemoryOpts { reserve_pct: None }
        mode => mode None
        mode shadow => mode Some(Shadow)
        mode decide => mode Some(Decide)
        doctor --reset --clear => DoctorOpts { clear: true, reset: true }
        setup --apply => setup apply=true
        hook => hook None
        hook --try x => hook Some("x")
        mcp => mcp
        estimate --mem 3G --label=b --lock phone --json make --json => estimate Some(Label([98])) Locks(["phone"]) Some(Mib(3072)) ["make", "--json"] json=true
        estimate -- make => estimate None Locks([]) None ["make"] json=false
        runs => RunsOpts { label: None, last: 10, json: false }
        runs --label b --last=3 --json => RunsOpts { label: Some(Label([98])), last: 3, json: true }
        free --json => free json=true
        stats --label b --json => StatsOpts { label: Some(Label([98])), json: true, fit: false }
        stats --label= => StatsOpts { label: None, json: false, fit: false }
        stats --fit => StatsOpts { label: None, json: false, fit: true }
        report => ReportOpts { days: 7, json: false }
        report --days=30 --json => ReportOpts { days: 30, json: true }
        replay => replay json=false
        replay --json => replay json=true
        learn => learn compare=false json=false
        learn --compare --json => learn compare=true json=true
        version => version
        --version => version
        help => help None
        --help => help None
        run --restart=yes -h => help Some("usage: evenkeel run ")
        no-stop --help => help Some("usage: evenkeel no-stop <id> ")
        version --help => help Some("usage: evenkeel version")
    "#;

    /// What is refused, and the message. An unknown option is refused, as are one-dash long
    /// options and other spellings of booleans and integers.
    /// Mutation: accept `--refusal-code N` in run, and its row reddens.
    #[test]
    fn refusals() {
        let long = format!("run --label {} true", "x".repeat(129));
        let table = format!("{REFUSALS}\n{long} => label is 129 bytes, at most 128");
        for (line, want) in cases(&table) {
            let Err(e) = p(line) else {
                panic!("{line} parsed")
            };
            assert_eq!(e.msg.as_deref(), Some(want), "{line}");
        }
    }

    const REFUSALS: &str = r#"
        run --refusal-code 70 -- true => invalid option '--refusal-code'
        run --independent -- true => invalid option '--independent'
        run --same-group -- true => invalid option '--same-group'
        run -mem 1G -- true => invalid option '-m'
        run --no-wait=true -- true => unexpected argument for option '--no-wait': "true"
        status --observe 10s => invalid option '--observe'
        start --label x => invalid option '--label'
        start @ --no-wait => invalid option '--no-wait'
        trim --label x => invalid option '--label'
        watch enforce --for 1h => invalid option '--for'
        report --days 0x10 => --days 0x10: want 1 to 36500
        report --days=-1 => --days -1: want 1 to 36500
        report --days 36501 => --days 36501: want 1 to 36500
        forward => unknown command "forward"
        --json => unknown command "--json"
        run --mem 1G => no command given
        run --mem => missing argument for option '--mem'
        run --mem 0 true => --mem 0: want a size of more than 0, such as 3G or 768M
        run --restart=maybe true => --restart maybe: want yes or no
        run --on-timeout x true => --on-timeout x: want run or fail
        run --timeout -1s -- true => --timeout -1s: want a duration of 0 or more (0 means no limit)
        cancel => cancel takes a ticket id or --label
        cancel @ --label b => cancel takes a ticket id or --label
        start @ @ => start takes a ticket id
        move @ => move takes a ticket id or --label, and one of --first, --last, --before, --after
        move @ --first --last => move takes a ticket id or --label, and one of --first, --last, --before, --after
        quiet => quiet takes one ticket or hold id
        trim => trim takes one hold id
        trim % --to 0 => --to 0: want a size of more than 0, such as 6G or 6144M
        stop % % => stop takes one hold id (the id evenkeel status shows on a hold's line)
        watch off => watch takes observe, enforce or config
        memory 20 => memory takes a whole percent from 0% to 100%, such as 20%
        memory --reserve 4G => invalid option '--reserve'
        mode observe => mode takes shadow or decide
        run --queued soon true => --queued soon: want a duration, such as 90s
        run --lock Phone true => --lock Phone: want a name of a to z, 0 to 9, -, _ and ., such as phone, at most 4
        run --lock= true => --lock : want a name of a to z, 0 to 9, -, _ and ., such as phone, at most 4
        run --lock a,b,c --lock d,e true => --lock d,e: want a name of a to z, 0 to 9, -, _ and ., such as phone, at most 4
        estimate --json => no command given
        estimate --shadow -- make => invalid option '--shadow'
        runs --last 0 => --last 0: want 1 to 100000
        free x => free: unexpected arguments
        mcp x => mcp takes no arguments
        stats --fit --json => --fit goes with no other option
        stats --fit --label b => --fit goes with no other option
        status extra => status: unexpected arguments
        doctor x => doctor: unexpected arguments
        version extra => version takes no arguments
        cancel xESC => "x\x1b" is not a ticket id (the id column of `evenkeel status`)
        stop @x => "00000000000000000001-0000000002-000003x" is not a hold id (the id evenkeel status shows on a hold's line)
    "#;

    /// Mutation: accept a number with no unit, and the `90` case reddens.
    #[test]
    fn durations() {
        for (s, want) in cases(DURATIONS) {
            let got = parse_duration(OsStr::new(s)).map(|d| format!("{d:?}"));
            assert_eq!(got.as_deref().unwrap_or("none"), want, "{s}");
        }
        for s in [
            "", "90", "1.5", "-1s", "+1s", "1d", "1us", "1ns", "1h-30m", ".5s", "1.s", "00", "1 s",
            "s",
        ] {
            assert_eq!(parse_duration(OsStr::new(s)), None, "{s}");
        }
    }

    const DURATIONS: &str = "
        90s => 90s
        10m => 600s
        1h30m => 5400s
        1.5s => 1.5s
        0 => 0ns
        0s => 0ns
        2.345s => 2.345s
        1.05s => 1.05s
        250ms => 250ms
        1m30.5s => 90.5s
        0.000000001s => 1ns
        2562047h47m16.854775807s => 9223372036.854775807s
        2562047h47m16.854775808s => none
        99999999999999999999999h => none
        1.0000000001s => none
    ";
}
