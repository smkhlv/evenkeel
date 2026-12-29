# evenkeel: notes for coding agents

evenkeel is a queue for the heavy commands of one user on one computer: a command line program, a hook and an MCP server
in one binary. It is a fork of Robosled 1.2.0. [README.md](README.md) says what it does, [docs/queue.md](docs/queue.md)
how it decides, [PROTOCOL.md](PROTOCOL.md) what is on disk, and [CONTRIBUTING.md](CONTRIBUTING.md) how to change it.
Read the part your task touches.

## Map

| Where | What |
|---|---|
| `crates/evenkeel-sys` | System calls, and all `unsafe` code |
| `crates/evenkeel-core` | Everything that decides. Prints nothing, chooses no exit status |
| … `src/store/` | The state directory: tickets, holds, locks, the log of runs |
| … `src/engine/decide/` | Who may start. Pure: the live queue and `replay` both call it |
| … `src/learn/` | The model: linear, trees, a small neural network |
| … `src/{slow,free,runstats,daemons,memsample}.rs` | Reasons for slow runs, what holds memory, figures of a label, build daemons, measuring |
| `crates/evenkeel` | The program |
| … `src/cli.rs` | Every command, option and help text |
| … `src/cmd/run/` | `evenkeel run`: `mod.rs` → `wait.rs` → `child.rs`, `tick.rs`; `ladder.rs` when the queue is broken |
| … `src/cmd/hook/` | The hook of Claude Code: reads a shell line, finds heavy commands in it |
| … `src/cmd/{setup,mcp,doctor}.rs` | The plugin's installation, the MCP server, the check-up |
| `plugin/` | The plugin for Claude Code. The binary carries these files |
| `docs/plan.md` | What is done and what comes next |

## Commands

```sh
cargo check -p evenkeel-core                                      # the quickest answer
cargo test -p evenkeel --features evenkeel/testhooks --test hook  # one test file
cargo test --workspace --features evenkeel/testhooks              # everything
```

The whole list to pass before a commit is in [CONTRIBUTING.md](CONTRIBUTING.md#test). A full test run starts hundreds of
processes and takes minutes: put it through the queue of the machine you are on, in the background.

## Rules

- Change `PROTOCOL.md` together with what is on disk. It wins over the code.
- Never run a test, or a trial of your own, on the real queue: set `EVENKEEL_STATE_DIR` to a new folder.
- See a new test fail before you trust it: break the code it guards, on purpose, and put it back.
- No new dependency, no network connection, no `unsafe` outside `evenkeel-sys`.
- Whatever breaks inside evenkeel, the command still runs, and heavy ones one at a time.
- Do not push, and never to `upstream`: that is Robosled's repository.
- Write no `CLAUDE.md`: Claude Code reads this file only while there is none.

## Traps

- Start cargo **inside** this repository. Elsewhere it takes another toolchain, and the build fails.
- A new command or option goes into `cli.rs` (`Command`, `USAGE`, its own usage text, the parser, the table in the tests)
  and into all three files of `completions/`. The test `completions` compares them with the program.
- Tests of the older parts expect the memory rule, which `tests/support/run.rs` switches on. A test of the slots writes
  `rule = "slots"` into its configuration.
- The state directory has to be `0700`. One made by hand with `mkdir` is refused.
- A new file of the plugin goes into `FILES` in `cmd/setup.rs`, or nobody gets it.
- `docs/agent-setup.md` begins with the paragraph that `evenkeel setup` prints. A test keeps the two the same.
- `cargo fmt` may move the text you are about to replace: read it again.
