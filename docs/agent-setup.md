# evenkeel for coding agents

An agent that starts heavy commands on its own has to send them through the queue. There are three ways, from
the one that needs no cooperation to the one that rests on it:

| Way | For | What it takes |
|---|---|---|
| The hook puts `evenkeel run --` in front of heavy commands | Claude Code | `evenkeel setup --apply` |
| The project's own scripts call `evenkeel run` | Every agent and every person | One line in each script |
| The agent reads that it should | Every agent that reads an instructions file | The paragraph below |

`evenkeel setup` says what it would do on this machine, and changes nothing. The paragraph it prints for the
instructions file (`AGENTS.md`, `GEMINI.md` and the like):

```markdown
Heavy commands (builds, test suites, type checks) run through evenkeel, a queue that all agents on this
machine share: `evenkeel run -- <command>`. It waits for its turn, runs the command and exits with the
command's own status. Run it in the background if your shell has a time limit, and do not start it again
while it waits. Add `--lock <name>` for something only one command may use at a time, such as a phone or a
simulator. Servers and watchers, which never end, run without it.
```

A test keeps the two texts equal.

## Claude Code

```sh
evenkeel setup --apply
```

This writes the plugin, which the program carries, to `~/.local/share/evenkeel/claude-code` and runs the two
`claude plugin` commands that install it from there. Nothing is downloaded. Do it again after an update of
evenkeel: `evenkeel doctor` says when the plugin is of another version, or calls a program that is gone.

The plugin has a hook, an MCP server and three skills; [its README](../plugin/README.md) lists them. It costs
about 230 tokens a session, and a skill's text only when the agent uses it (`claude plugin details
evenkeel@evenkeel`, Claude Code 2.1.322).

To take it out:

```sh
claude plugin uninstall evenkeel@evenkeel
claude plugin marketplace remove evenkeel
```

### What the hook does

Before each shell command Claude Code asks `evenkeel hook`. When the command starts a heavy program, the hook
answers with the same command, `evenkeel run --` put before that program:

```text
cd core && cargo test 2>&1 | tail -40
cd core && evenkeel run -- cargo test 2>&1 | tail -40
```

`evenkeel hook --try 'COMMAND'` shows what it would make of a command. It never approves or refuses one. It
leaves alone:

- a line it does not fully understand, such as one with a `case`, a function or a syntax error, and a script
  passed as text (`bash -c '…'`);
- a command with `EVENKEEL_HOOK=off` in front of it;
- servers and watchers (`npm run dev`, `npm run test:watch`, `vitest --watch`);
- a command, or a whole line, that a deny or ask rule of yours is about, in any of Claude Code's settings files.
  It cannot see rules given on Claude Code's command line (`--settings`, `--disallowedTools`), and where a device
  manager sets the rules it leaves every command alone.

Which commands are heavy is in `crates/evenkeel/src/cmd/hook/shapes.rs`; `[hook]` in `config.toml` adds
your own and takes some out.

Three things are different for a command that the hook has changed:

- **Its time limit is the longest that Claude Code allows,** 10 minutes unless you changed that, whatever limit the
  agent chose. The wait for a turn counts towards it, and a command must not be ended because it waited. So one
  that hangs in the foreground is ended later than the agent meant. Under `evenkeel mode shadow` nothing waits, and the
  agent's own limit stays.
- **An alias or a function of your shell is not used.** evenkeel starts the program of that name. If your
  `cargo` is an alias with options, put them into Cargo's own configuration.
- **`$!` is the pid of evenkeel** when the command was started with `&`. `kill` reaches the command through it;
  `kill -9` ends evenkeel alone, and the command goes on.

**Allow rules.** The rules are checked against the command as the hook returns it. A rule that allows
`./gradlew` does not cover `evenkeel run -- ./gradlew check`. Add the narrow one,
`Bash(evenkeel run -- ./gradlew *)`. **Never allow `Bash(evenkeel run *)`**: it allows every command there is.

### The MCP server

`evenkeel mcp` answers over stdin and stdout. Its four tools are commands of evenkeel's that only read:

| Tool | Command | Answers |
|---|---|---|
| `status` | `evenkeel status` | What runs, who waits and for what |
| `estimate` | `evenkeel estimate -- COMMAND` | How long a command takes, how much memory it reaches, when it would start |
| `runs` | `evenkeel runs` | How the latest runs went, and why the slow ones were slow |
| `free` | `evenkeel free` | What holds memory and could give it back |

No tool starts a command: an MCP call has a time limit, and a queued build may wait longer than that. The shell
tool of an agent can run it in the background and hears when it ends.

## Other agents

- **MCP.** The server is the command `evenkeel mcp`. For Codex: `codex mcp add evenkeel -- evenkeel mcp`.
- **Skills.** After `evenkeel setup --apply` they are in `~/.local/share/evenkeel/claude-code/plugin/skills`, in
  the Agent Skills format.
- **The hook** is for Claude Code alone. Codex accepts a changed command only from a hook that also approves
  it, which would take its own question to you away.

None of this has been tried in an agent other than Claude Code.

## A script of the project's

```sh
if command -v evenkeel >/dev/null; then
  exec evenkeel run --label "$(basename "$0")" -- ./gradlew check "$@"
fi
exec ./gradlew check "$@"
```

It works where evenkeel is not installed, such as in CI. Under the hook the script is not queued twice: a run
inside a run takes no second place.

## What an agent sees

A command that starts at once prints nothing of evenkeel's. Otherwise there are lines on stderr:

- `evenkeel: waiting for a slot: position 2 (40s); 2 of 2 slots are taken; holders: …`: it waits its turn. It
  must not be started again.
- `evenkeel: waiting to join the queue: pid 4711 has kept the queue to itself for 12s; …`: another evenkeel was
  stopped at the wrong moment. The run waits up to two minutes for it and then goes on without the
  queue, one heavy command at a time. Tell the user.
- `evenkeel: gradlew check@app was slow: it took 14m56s, usually 4m11s …; 1.7 heavy runs went on beside it …`:
  the run is over, and this is why it took long.
- `evenkeel: … was slow …; its record does not say why`: nothing in the record explains it.
- `evenkeel: …/target/debug/deps holds 510000 files …`: Cargo's build folder is so full that every new program in it
  starts slowly. `cargo clean` empties it; the next build then starts from nothing.
- `evenkeel: memory stop 1 of 3: …`: only for a command marked as safe to run again. evenkeel stopped it to
  protect the machine and starts it again itself.
- a line that says the command runs outside the queue: evenkeel itself has a problem, and the command still runs
  ([how it fails](queue.md#when-evenkeel-itself-breaks)).

## In a sandbox

Run `evenkeel doctor` inside the sandbox the agent uses for builds. The state directory
(`~/Library/Application Support/evenkeel`, on Linux `~/.local/state/evenkeel`) and its neighbour with `.spare`
at the end have to be writable there; else every command runs outside the queue. A sandbox may also hide the
process list, and then the memory of build daemons is not counted.
