# Changelog

What a user, or the author of another client of the [protocol](PROTOCOL.md), would notice. Versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html); before 1.0.0 any version may change anything, and this file
says what it changed.

## 0.1.0 (not released yet)

evenkeel begins as [Robosled 1.2.0](https://github.com/robosled/robosled/tree/v1.2.0) under another name. What Robosled
changed before that is in its own
[changelog](https://github.com/robosled/robosled/blob/v1.2.0/CHANGELOG.md). Below is what is different here.

### Added

- **Two slots.** By default at most two heavy commands run at once, first come, first served. Robosled's rule, by the
  memory that is free, is `[queue] rule = "memory"`.
- **Light runs.** A command that is expected to be short and small takes no slot and starts at once.
- **Locks.** `--lock NAME`, or `lock` in `needs.toml`: one command at a time may hold a name, and the others pass.
- **Shadow mode.** `evenkeel mode shadow` for the whole machine, `run --shadow` for one command: it starts at once, and
  what the queue would have done is recorded.
- **`evenkeel replay`** plays the recorded runs again under other rules, by the live queue's own decision.
- **A model** of run times and memory, learned from the log. A linear one does it; boosted trees and a small neural network
  are compared with it once a week. `evenkeel learn` shows how good it is.
- **Build daemons.** The memory and CPU time of the Gradle and Kotlin daemons that work for a command count as its own.
- **Reasons for slow runs**, at the end of the run, in `evenkeel runs` and in `evenkeel report`.
- **`evenkeel estimate`** says how long a command takes and when it would start. **`evenkeel free`** lists what holds
  memory without need, and stops nothing.
- **`evenkeel mcp`**, an MCP server that answers `status`, `estimate`, `runs` and `free`.
- **A plugin for Claude Code** that the program carries: the hook, the server and three skills. `evenkeel setup --apply`
  installs it without the network.
- **A record to learn from.** A line of the log also holds the words of the command as keyed hashes, its worktree, CPU
  time, the daemons' part of the memory, and the machine's state at the start and over the run.

### Changed

- **When evenkeel is out of order**, heavy commands start one at a time through a second lock. Robosled starts them
  all. The third such start in a row shows a notification.
- **A run is stopped only if somebody said it may be.** `--restart` is no longer required; without it nothing is
  stopped. `restart = true` in `needs.toml` says it for a label.
- A command that nothing may stop stays in its caller's process group, so whoever kills the caller's group ends the build
  too.
- The line about memory at the end of a run is shown only where memory decides: under the memory rule, or after a run was
  stopped for it.
- **The hook is part of the program** (`evenkeel hook`) and needs no Python. It puts `evenkeel run --` in front of heavy
  commands by itself, where Robosled's refuses the command and offers another. It reads a line as the shell does, and
  leaves alone what it does not fully understand, servers and watchers, and what the agent's own rules deny or ask about.
- The process that waits for its turn or watches a run gives up a queue whose lock a stopped client holds for 120 s.
- **A run inside another's command** is recognised also when the command cleared its environment, and when a build daemon
  started it for the command. Before, it waited for the slot of the run that waited for it.
- **`evenkeel stop` ends any run that is named to it,** unless it is marked do-not-stop. Before, it refused every run that
  the watchdog may not stop, which here is nearly all of them. `stoppable` in `status --json` follows. What a stopped
  script had started ends with it, where it would go on without a slot. When something goes on all the same, `stop` says
  so.
- **`evenkeel doctor` also looks at `needs.toml`,** names every table and key in the two settings files that means
  nothing, a damaged run log, and a process that keeps the queue to itself, also one that is no evenkeel. A run that such a
  process keeps out says so after 10 seconds.
- The label that a command gets by itself, and what the model knows it by, are those of the command that launchers run,
  also when they have options: `timeout -k 5 600 make` is `make`. Homebrew's `gtimeout` counts too, and `npx --yes jest`
  is `npx jest`.
- A waiting run names as holders those that have a slot, not a run that has ended and left a process behind. A script whose
  interpreter does not exist is told from one that is missing.
- A command starts as from a shell: what the caller has at descriptor 3, such as the job server of `make -j`, stays there; a
  relative entry of `PATH` counts; and a script without a `#!` line runs in `/bin/sh`.

### Removed

- The pool of several machines: runs sent over ssh, `[pool]`, `--where`, `--needs-env`, `sent[]` in `status --json`, exit
  status 69, and section 25 of the protocol.
- The website, the installer, the packages for PyPI, crates.io and Homebrew, the release workflows, the recorded
  measurements and the calibration data.
- The Codex plugin. Codex and other agents get a paragraph for their instructions file, the MCP server and the same skills
  ([Coding agents](docs/agent-setup.md)).

The number of the on-disk format is still 8. evenkeel has a state directory of its own, so it and Robosled do not see
each other.
