# evenkeel: the plan

**Status, 2026-12-29: stages 1 to 3 are written and tested. evenkeel is installed on its author's Mac and records real
runs there since that day. It decides nothing yet: [what is left](#4-what-is-left) needs days of records.**

evenkeel decides when heavy commands (builds, test runs) may start on one Mac shared by several coding agents. It measures
every run, learns from it, and says why a run was slow. It is a fork of
[Robosled](https://github.com/robosled/robosled) 1.2.0 (MIT).

Words used below:

- **Two slots**: today's queue on that Mac, a script of the project that evenkeel is tried on. Two heavy commands run, the
  rest wait.
- **Need**: the memory a run is expected to reach. **Room**: the memory macOS can hand out without swapping, as Robosled
  counts it.
- **Linked daemon**: a process outside the command's process tree that works for it, such as Gradle's.
- **Time to result**: from the moment a command is asked for to its exit, waiting included.
- **The old history**: 15,051 builds and test runs since August, put together from the agents' logs. Their times are
  recorded; their CPU time and memory are assumed from the kind of command.

## 1. What we measured

On that Mac (M1 Pro, 10 cores, 16 GB), 2026-12-29.

| Question | Answer | What follows |
|---|---|---|
| Does the base work here? | 777 of its tests passed, 0 failed, 1 skipped | The base is sound |
| What does evenkeel cost? | 2 MB of memory and 0.1 % of one core while a command runs, 17 ms per start | Cheap enough for every heavy command |
| Does Robosled's starting rule suit this Mac? | **Not with so little memory free.** It starts a command when the need fits the room, and takes 4 GB for one it does not know. The room was 1.9 to 3.6 GB at every look. At 2.7 GB it let six commands that asked for 2 GB or more go one at a time | evenkeel starts with two slots |
| And with more memory free? | On the old history the two rules come out even once two heavy builds fit. With room for more of them, Robosled's gives results up to 38 % sooner | It stays, as `rule = "memory"` |
| One at a time, or two? | Two. Mean time to result on the old history: 1 h 04 min one at a time, **14 min 42 s two** | Start from two slots |
| Or three? | 9 min 19 s, but more than half of the memory in use for 62 h instead of 2.4 h | Not on assumed figures. The records decide |
| What can a better order win? | 19 to 38 % if every length were known. **By the model's forecasts between 1 % sooner and 5 % later** | Not built. The first replay had said 6 % at most; it took every run to be equally slowed |
| What do unusually slow runs cost? | 517 runs took 81 h longer than usual. 201 of them ran beside more heavy runs than usual | evenkeel says why, run by run |
| Where is Gradle's memory? | Outside the command. A real build's recorded peak is 1,002 MiB, `top` says 1,001 | Linked daemons are counted |
| Does stopping an idle daemon help? | It gives back about half of its size: 331, 245 and 261 MiB from daemons of 567, 569 and 545 | `evenkeel free` lists them and says how to stop them. It stops nothing |
| Do agents run the same thing twice at once? | Never, in 15,051 runs. The same command again within a minute of a success is 1 % of the hours | Joining identical runs is not built |
| May a hook change a command in auto mode? | Yes, when it leaves the permission to the agent's rules. Tried in two real sessions of Claude Code 2.1.322 | The hook puts `evenkeel run --` in front by itself |
| Is the base's Python hook light? | It takes 60 ms of processor time for every shell command of an agent, ours 5 | It is part of the program |
| Which commands does a hook find? | Of 4,333 recorded runs of two minutes and more, Robosled's takes 9 % as shipped and ours 54 %. Robosled may stop a run and start it again, so its hook leaves Gradle and Xcode out on purpose. The rest are the project's own scripts | Those go into `[hook] heavy` |

## 2. Decisions

1. **Never worse than two slots.** evenkeel starts with today's rule. Memory, CPU and the model change a decision only
   where recorded runs show a gain.
2. **Measure first, decide later.** For the first days evenkeel only records, and writes down what it would have decided.
3. **The CLI starts commands, the MCP server answers questions.** Both use the same code.
4. **It never kills a command**, unless somebody marked that command as safe to run again.
5. **No raw command lines on disk.** A record holds a short label and keyed hashes of the words: a command can carry a key
   or a password.
6. **No background service.** Each run measures itself.
7. **Upstream stays reachable.** The history is kept and pushing to it is switched off. The rename is a script
   (`scripts/from-upstream.py`), so an upstream fix goes through the same script and applies here.
8. **Ideas from other tools, not their code** (admit, qex, CPUPlumber).

## 3. What is built

### Stage 1. Record

- [x] The hook tried in a throwaway project.
- [x] The repository made ours: the pool, the site, the packages and the release machinery cut, the rest renamed by script.
- [x] Linked daemons counted.
- [x] Records with what learning needs.
- [x] Shadow mode, for one run (`--shadow`) or the machine (`evenkeel mode shadow`).
- [x] The project's slot script starts its commands through `evenkeel run --shadow` when evenkeel is installed. In use since
      2026-12-29.

### Stage 2. The queue

- [x] `evenkeel replay`, through the live queue's own decision.
- [x] Two slots; light runs that take none; two options that stay off until a replay on real records recommends them:
      `guard` (the next one waits while the machine is losing time to memory) and `small` (a long command that uses little
      takes no slot).
- [x] Locks: `--lock phone`, or `lock` in `needs.toml`.
- [x] The failure ladder ([how it works](queue.md#when-evenkeel-itself-breaks)), each step with a test that breaks it.
- [x] One switch for the whole Mac: `evenkeel mode shadow|decide`.
- [x] The hook, `evenkeel hook`.
- [x] Robosled's Go tests moved to Rust, the Go suite deleted: 40 of 49 ported, nine were already covered.

### Stage 3. What the others do not have

- [x] Why a run was slow: more to do, heavy runs beside it, other programs, or memory.
- [x] The model: linear first, trees and a neural network compared with it once a week ([how](queue.md#how-it-learns)).
- [x] `evenkeel estimate`, `runs`, `free`, and the MCP server over them.
- [x] A plugin for Claude Code with three skills; a paragraph, the server and the same skills for other agents.

### How it was tried

- **Tests**: 826 with the pause points that only tests have, 676 without them, none failed. The tests of the new rules
  were seen to fail on code that breaks them.
- **Random input** for everything that is read from a file, a command line or an agent: 17 million tries in two rounds,
  nothing found.
- **An agent told to break it**, for 30 minutes, and then twice for 10 on the fixes alone. It found 14 faults that would
  have mattered. The worst: a script without a `#!` line did not start, runs inside runs could wait for each other for
  good, `make -j` lost its job pipe, the hook passed an alias over, a long suite passed for light, and `stop` could end a
  program that the command had not started. All are fixed, each with a test.
- **Two sessions of Claude Code** with the plugin, in a profile made for that.
- **The same in the profile that is in daily use**, after `evenkeel setup --apply`. In auto mode the command that the hook
  returned ran without a question and was recorded, and the MCP server answered. The other plugins and settings stayed as
  they were.

Not tried: a working day of real builds through the queue, real memory pressure, Linux.

### Known gaps

- `evenkeel stop` cannot end a command whose `evenkeel run` was killed. It points to `evenkeel doctor`, which says how to
  find it.
- Some launchers hide the command from its label: `env -i …` is `env`, `npx -p typescript tsc` is `npx`. The name of a
  test is part of it: `cargo test parse` and `cargo test print` have two. In 4,555 recorded `cargo test` that was
  written three times.
- A long command that differs from short ones only in a value or in its folder can pass for light, until it has been
  recorded once or twice. Telling folders apart would keep 10 of 25 such runs out of 3,215 back, and a quarter of the
  short ones.
- Nothing warns of a disk that is almost full. On the day this was written build folders filled it once, and no command
  could start.
- Three tests in `run_wait.rs` count seconds and can fail at a load of several hundred. Alone they pass, also then.
- `evenkeel setup --apply` calls the `claude` on the `PATH`. One older than the desktop app's rewrites the list of installed
  plugins and drops a field that the app had written there (`entryDeclarations`, 2.1.322 against 2.1.358). The plugins
  still load, and the app puts most of the fields back.

### What came out differently

- **The model does not choose the order.** It says who is light, and how long things take.
- **A record has no fingerprint of the files and no count of compiler processes.** The number of changed files had foretold
  nothing in the old history, and CPU time says the same as the compilers' count. What ran beside a run is worked out
  from the log.
- **Nothing is stopped by default.** Robosled makes the caller say yes or no on every run; here silence means no.
- **A command that may not be stopped stays in its caller's process group**, so an agent that gives up on a build ends the
  build, as it did without evenkeel.
- **More was cut than planned**: also Robosled's calibration data, its measurements and its Codex plugin.

## 4. What is left

1. **Start recording.** Done on 2026-12-29: the changed slot script is on the project's main branch, and the plugin is in
   the Claude Code of that Mac. Two things are not recorded: builds of a working copy that still has the old script, and
   commands of a session that was open before and has not had `/reload-plugins`.
2. **Collect 200 heavy runs**, 3 to 4 days at 62 a day, in `shadow`. No command may fail or change its exit status because
   of evenkeel.
3. **Look at the records**: `evenkeel replay`, `evenkeel learn --compare`, `evenkeel report`. They say whether two slots
   are still right, and whether `guard`, `small` or a third slot wins anything. A change is recommended when it brings
   results 5 % sooner at the likely slowdown, no later at either end of the range, and keeps memory over half for no
   longer.
4. **Switch to `decide`**, once no copy of the old slot script is in use: it has no evenkeel in it, and the two would count
   their slots apart. Three working days on `decide` must be no slower for the same commands than the days in shadow.
5. **Compare for one night.** One set of real commands at fixed commits, started at the intervals of a recorded day, three
   times each in rotating order: two slots, plain Robosled, evenkeel. We compare the mean and the slowest tenth of time to
   result, pages swapped in per minute, swap growth and failures.

**evenkeel stays** if, against the better of the other two, it either cuts the mean time to result by 10 %, or is no slower
and halves the swapping; in both cases with no failure of its own. Otherwise we go back to the better one. The
first release waits for that.

## 5. Not now

Other machines, Linux (the code stays, untested), a graphical interface, packages, following upstream releases, stopping
programs that evenkeel did not start.
