# evenkeel

**A queue for the heavy commands that several coding agents start on one computer.**

Every build and every test suite is made to use the whole machine. When each of four agents starts one, the
machine swaps, everything slows down, and tests fail that have nothing wrong with them. evenkeel lets two run at a
time and keeps the rest waiting. It measures every run, learns how long each command takes, lets the short ones
past, and says why a run was slow.

```sh
evenkeel run -- ./gradlew check
```

The command waits for its turn, runs, and exits with its own output and status. In Claude Code a hook puts
`evenkeel run --` in front of heavy commands, so the agents need not think of it.

> **Status: 0.1.0, in trial on one Mac.** The queue, the records and the tools for agents work. Whether evenkeel gives
> results sooner than a plain queue of two is not measured yet; [the plan](docs/plan.md) says how it will be.

## What it does

- **Tells short from long.** Two heavy commands run at once, first come, first served. One that evenkeel expects
  to be short takes no slot and starts at once.
- **Keeps apart what cannot share.** `--lock phone`: one command at a time, while the others pass.
- **Measures what a run really uses**, with its whole process tree and the Gradle and Kotlin daemons that work for
  it outside that tree.
- **Says why a run was slow:** more to rebuild, heavy runs beside it, other programs, or a machine short of memory.
- **Records before it decides.** In `shadow` mode nobody waits, and `evenkeel replay` tries other rules on the
  recorded runs.
- **Breaks gently.** With evenkeel out of order a command still runs, and heavy ones go one at a time instead of
  all at once.

## What it does not do

- It makes no command faster than it is alone, and it does not limit what a command uses.
- It sees only what is started through it.
- It stops nothing, unless you mark a command as safe to stop and run again.
- It has no background service, opens no network connection and sends nothing anywhere.

## Install

macOS on Apple silicon. There are no releases yet, so build it from the source. That needs
[Rust](https://rustup.rs) and takes a minute or two.

```sh
git clone https://github.com/smkhlv/evenkeel
cd evenkeel
cargo build --release --locked
mkdir -p ~/.local/bin                 # or any other folder on your PATH
install -m 755 target/release/evenkeel ~/.local/bin/evenkeel
evenkeel mode shadow     # to begin with: record, and let everything start at once
evenkeel setup           # says what it would do for Claude Code and other agents
evenkeel setup --apply   # does it
```

After a few days, when `evenkeel replay` has 200 long runs to go by:

```sh
evenkeel mode decide     # from now on the queue decides
```

[Coding agents](docs/agent-setup.md) has the details for Claude Code, other agents and scripts. To take evenkeel out:
`claude plugin uninstall evenkeel@evenkeel`, `claude plugin marketplace remove evenkeel`, then delete the program and
the folders under [Files](#files).

## What you see

The output below comes from a made-up history.

A command that has to wait says for what, and for about how long:

```text
evenkeel: waiting for a slot: position 1 (0s); 2 of 2 slots are taken; starts within about 5 min; holders:
gradlew check@app pid 38267 mem 3.3 GiB (0s), xcodebuild test@app pid 38268 mem 4 GiB (0s); if your tool has a
time limit, run this in the background or raise the limit
```

One that took far longer than usual says why, at its end and in `evenkeel runs`:

```text
$ evenkeel runs --last 3
the latest 3 runs, 2 slow
cargo check@core  ran 8s, waited 0s, exit 0, peak 690 MiB, ended 7m00s ago
gradlew check@app  ran 15m00s, waited 1m35s, exit 0, peak 3.3 GiB, ended 25m00s ago
  slow: it took 15m00s, usually 4m21s (the middle of 10 runs like it); other programs kept 8.5 cores busy, usually 0.8
cargo test@core  ran 9m20s, waited 0s, exit 0, peak 1.9 GiB, ended 38m20s ago
  slow: it took 9m20s, usually 3m04s (the middle of 10 runs like it); 0.6 heavy runs went on beside it on average, usually 0.0
```

And before you start something long:

```text
$ evenkeel estimate --label 'cargo test@core' -- cargo test
label     cargo test@core, 13 runs recorded
run time  about 4 min
memory    1.9 GiB, which 9 of 10 runs stay under
slot      it takes one
start     in about 14 min: 2 of 2 slots are taken; 2 runs in the queue already; holders: …
```

## Commands

| To run | |
|---|---|
| `evenkeel run -- COMMAND` | Run it once its turn comes. `--lock NAME`, `--label NAME`, `--timeout 10m`, `--no-wait` |

| To look | |
|---|---|
| `evenkeel status` | What runs, who waits, for what |
| `evenkeel estimate -- COMMAND` | How long it would take, and when it would start |
| `evenkeel runs` | The latest runs, and why the slow ones were slow |
| `evenkeel free` | Idle build daemons, simulators and large programs that hold memory, and how to stop each |
| `evenkeel report` | The last days: runs, waits, slow runs by cause |
| `evenkeel stats` | What each label's runs used |
| `evenkeel replay` | What another rule would have made of the recorded runs |
| `evenkeel learn` | How well runs can be foretold |
| `evenkeel doctor` | Whether everything is in order, and what to fix |

| To step in | |
|---|---|
| `evenkeel mode shadow` | Only record; `evenkeel mode decide` lets the queue decide |
| `evenkeel move`, `evenkeel start`, `evenkeel cancel` | Change the place of a waiting command, start it now, take it out |
| `evenkeel quiet`, `evenkeel stop` | Let nothing else start while this one runs; end it |

| For agents | |
|---|---|
| `evenkeel setup` | Install the plugin for Claude Code, and say what other agents need |
| `evenkeel hook` | What the plugin's hook calls; `--try COMMAND` shows what it makes of a command |
| `evenkeel mcp` | An MCP server with four tools that only read: `status`, `estimate`, `runs`, `free` |

`evenkeel COMMAND --help` says more on each, and [How the queue decides](docs/queue.md) explains the rules. A run ends
with its command's own status; 75 means that evenkeel refused to start it, such as after `--timeout`.

## Labels

evenkeel knows a command by its label. Without `--label` that is the program, up to two words after it, and the
repository: `gradlew check@app`, `cargo test@core`. All worktrees of a repository share it, and a program such as
`nice` or `timeout` in front does not count. The label ends at the first option, path or number, so every
`bash -c '…'` has the same one: give such a command a name of its own. Labels are written down, so never put a
secret in one.

## Configuration

Nothing has to be configured. `~/.config/evenkeel/config.toml` can change the rule and what the hook takes for heavy:

```toml
[queue]
slots = 2

[hook]
heavy = ["just ci", "./scripts/test.sh"]
light = ["cargo check"]
```

`~/.config/evenkeel/needs.toml` says what one command needs:

```toml
[needs."ui-tests.sh@app"]
lock = "simulator"
```

[How the queue decides](docs/queue.md#what-you-can-change) has every key.

## What it costs

Measured on an M1 Pro with 16 GB, under load:

| | |
|---|---|
| The program | 2 MB, no libraries to install |
| While a command runs | 2 MB of memory, 0.1 % of one core |
| To start a command | 17 ms, with 15,000 runs in the log |
| The hook, for each shell command of an agent | 5 ms |
| The plugin in Claude Code | About 230 tokens a session |

## Files

| Where | What |
|---|---|
| `~/Library/Application Support/evenkeel/` | The queue, the log of runs, the model |
| `~/Library/Application Support/evenkeel.spare/` | The lock used when that folder is out of order |
| `~/.config/evenkeel/` | Your configuration |
| `~/.local/share/evenkeel/claude-code/` | The plugin, written by `evenkeel setup --apply` |

The log holds labels, times and measurements. It holds no command lines: their words are hashed with a key that
stays on this machine. [SECURITY.md](SECURITY.md) has the whole list.

## Limits

- **macOS on Apple silicon** is what it is built and tested on. The code for Linux came with Robosled and is kept; it has
  not been run since the fork.
- **One user on one computer.** It does not queue across machines or between users.
- **A queue by agreement.** Whatever is not started through evenkeel runs when it likes. evenkeel sees that such
  programs keep the machine busy, but not which.
- **A new command is heavy** until it, or one that differs from it only in its values, has run a few times.

## Where it comes from

evenkeel is a fork of [Robosled](https://github.com/robosled/robosled) 1.2.0 by the robosled contributors (MIT): the
file protocol, the measurements, the watchdog and most of the tests are theirs. Robosled starts a command once
the memory it needs is free. That fits a computer with memory to spare; it is still there as `rule = "memory"`.
evenkeel adds the slots, light runs and locks, the build daemons, shadow and replay, the model, the reasons for slow
runs, the hook without Python, and the MCP server. It leaves out the pool of several machines.
[CHANGELOG.md](CHANGELOG.md) lists both.

Ideas, and no code, came from admit (counting daemons, short tasks that overtake), qex (locks) and CPUPlumber (telling
a busy machine from a fault in the code).

## Documents

| | |
|---|---|
| [How the queue decides](docs/queue.md) | The rules, locks, the model, what happens when evenkeel breaks |
| [Coding agents](docs/agent-setup.md) | Claude Code, other agents, scripts, sandboxes |
| [PROTOCOL.md](PROTOCOL.md) | The files and locks, exactly enough to write another client |
| [`status --json`](docs/status-json.md), [the local record](docs/telemetry.md) | Formats for other programs |
| [SECURITY.md](SECURITY.md) | What evenkeel trusts, writes down and runs |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to build, test and change it |

MIT licensed ([LICENSE](LICENSE)); the crates it uses are in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
