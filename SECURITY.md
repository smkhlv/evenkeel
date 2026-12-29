# Security policy

## Reporting a vulnerability

Report it privately: on the repository's [Security tab](https://github.com/smkhlv/evenkeel/security), choose **Report a
vulnerability**. If there is no such button, open an issue that says only that you have found a security problem, with
no detail of it, and you will be told where to send the rest. Give the version (`evenkeel version`), the system, and
the smallest sequence of commands that shows the problem.

A problem that Robosled has too belongs to its authors as well: their
[security policy](https://github.com/robosled/robosled/blob/main/SECURITY.md) says how to reach them. Whoever fixes it
here tells them before the fix is public.

The latest version is the one that gets fixes.

## What evenkeel trusts

evenkeel is a queue by agreement, for one user on one computer. **It is not a security boundary and enforces nothing.**

- **A command is queued because it asked.** Nothing holds back one that does not ask, or one that uses more than
  expected. evenkeel sets no limit on a command, and stops one only when somebody marked it as safe to run again or names
  it to `evenkeel stop`. It does that through the `evenkeel run` that started it, and signals nothing else but what a command
  named to `stop` had started and left behind.
- **Every process of yours is trusted.** The state directory is yours, and each of your processes can read and write
  it. One that means harm can stop inside the queue and block everybody, claim a place for good or damage the files. It
  could do worse without evenkeel. evenkeel notices many kinds of damage and then
  [gives its protection up step by step](docs/queue.md#when-evenkeel-itself-breaks), but it does not defend itself against
  you.
- **An agent's sandbox that may write to the state directory** reaches runs outside the sandbox: through the files there
  it can have a run stopped that was marked as safe to stop, start a waiting one, or hold back all others. Give a sandbox
  that access only where its processes may act on all of your runs.
- **Never share the state directory** between users or computers. evenkeel refuses network, FUSE and VM-shared
  filesystems.

## What it runs

evenkeel starts the command you give it, as you, with your environment and without a shell of its own. Apart from that it
starts:

| Program | When |
|---|---|
| `/usr/bin/osascript` | To show a notification, at the third command in a row that starts outside a broken queue. The text is an argument, never part of the script |
| `claude plugin …` | In `evenkeel setup --apply` and `evenkeel doctor`, from your `PATH` |
| `getent` | On Linux, when the system's lookup finds no home directory, from a fixed path |

It opens no network connection. `evenkeel status --docker` reads Docker's socket on this computer, only with that option.
Looking up your home directory goes through the system, which may ask a directory service such as LDAP.

## The hook for coding agents

`evenkeel hook` reads the shell command that Claude Code is about to run and may answer with the same command and
`evenkeel run --` in front of its heavy programs. It approves nothing and refuses nothing, so **the agent's own permission
rules decide**, and they see the changed command.

- **A rule that denies or asks about a command keeps the hook away from it.** Otherwise `evenkeel run --` in front would
  take the command out of the rule. The hook reads the rules of the user, the project and the machine's administrator
  (`settings.json`, `settings.local.json`, `managed-settings.json` with its folder, and what an organisation's server
  sent). When one of these files cannot be read, or a device manager sets the rules, it leaves every command alone.
- **It cannot see rules given on Claude Code's command line** (`--settings`, `--disallowedTools`). If you rely on
  those, do not install the plugin, or put the rules into a file.
- **Never allow `Bash(evenkeel run *)`.** `evenkeel run` starts any command, so that rule allows every command there is.
  Allow what you mean: `Bash(evenkeel run -- ./gradlew *)`.
- **When the hook fails, the command runs unchanged.** That costs a place in the queue and nothing else.

It keeps no copy of a command. A line it does not fully understand it leaves alone, since a wrong change could alter what
the line does.

## The MCP server

`evenkeel mcp` talks over stdin and stdout with the agent that started it. Its four tools only read, none starts or stops
anything, and none takes a path to read from; `estimate` takes a folder, to know the project a command belongs to. Its
answers show labels, process names and ids of all your runs to that agent.

A label is text that some command chose. An agent should read it as data: control characters are escaped, but the words
are as they were given.

## The plugin's files

`evenkeel setup --apply` writes the plugin into `~/.local/share/evenkeel/claude-code` and has Claude Code install it from
there. Claude Code reads the hook and the server from that folder at every session, so whoever can write there can
have a program of their own started. It is yours alone to write, like `~/.claude`. `setup` refuses to write through a link.

## What is written down

| Where | What it holds |
|---|---|
| `log/runs.jsonl` | For each run its label, times, exit status, memory, CPU time and the machine's load; the words of its command, its form and its worktree as hashes |
| `log/words.key` | The key of those hashes. Without it nobody can try likely words against them; with both files one can |
| `log/model.json` | What the model learned from the log: numbers, keyed by those hashes |
| `queue/`, `holds/` and other small files | The label, process id and need of what waits and runs, while it does |
| `telemetry/` | Only with `[telemetry] enabled = true`: more on every run and samples of the machine, with the names of its largest processes |
| `evenkeel.spare/` beside the state directory | The label and the reason of each start outside a broken queue |

**A label is written in clear.** Without `--label` it is the program's name, up to two words after it, and the name of the
repository's folder. `deploy hunter2` becomes `deploy hunter2@app`: give `--label` to a command whose first words may be a
secret. evenkeel writes down no command line and no environment.

## State directory policy

[`PROTOCOL.md` section 4](PROTOCOL.md#4-state-directory-and-filesystem-policy) has the full rules. In short:

- It is `~/Library/Application Support/evenkeel/` on macOS and `~/.local/state/evenkeel/` elsewhere. `~` comes from the
  password database, never from `$HOME`. `EVENKEEL_STATE_DIR` replaces it, for tests, and moves the configuration with
  it. Never point it below a folder that another user can write to.
- Folders are made with mode `0700` and files with `0600`. A state directory open to group or others is refused, and
  `evenkeel doctor` names the `chmod` that closes it. Only the mode is looked at: on macOS an access control list that lets
  somebody else in is not noticed.
- Every file has to be of the expected kind, yours, no link, and writable by nobody else. Otherwise it is an error, and
  inside the queue the entry is ignored.
- Descriptors are closed when a program is started, except the one that the command keeps on purpose: its place in the
  queue lasts as long as something holds it.
- `evenkeel doctor --reset` makes the directory anew, and refuses while anything runs or waits.

## Out of scope

A process of the same user that blocks or misleads the queue; anything that needs write access to your state directory,
configuration or plugin folder; a command that uses more than expected. Reports on these are welcome as ordinary issues when
evenkeel could notice or explain the situation better.
