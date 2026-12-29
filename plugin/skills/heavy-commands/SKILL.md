---
name: heavy-commands
description: How to run builds, test suites and other heavy commands through evenkeel, the queue that several agents on this machine share. Use before running a project's own build, test or check script, when a command prints lines that start with "evenkeel:", or when one prints nothing for a long time.
---

# Run heavy commands through evenkeel

Several agents work on this machine. evenkeel lets a few heavy commands run at once and keeps the rest
waiting, because too many at once make every one of them slower.

```sh
evenkeel run -- ./gradlew check
```

The command waits for its turn, runs, and exits with its own status and output.

## When to put `evenkeel run --` in front

- **A build, test suite, type check or linter over a whole project.** In Claude Code the plugin's hook does
  it for the usual ones (`cargo`, `gradlew`, `xcodebuild`, `npm test`, `go test ./...`). It does not know a
  project's own scripts: put it in front of `./scripts/test.sh` yourself, unless the script does it.
- **Not** in front of what serves, watches or never ends: it would keep a place in the queue for good. Nor in
  front of quick commands such as `ls`, `git status` or one small test.

It goes right before the program, after `cd` and variables:

```sh
cd app && RUST_LOG=info evenkeel run -- cargo test 2>&1 | tail -40
```

For several commands as one job: `evenkeel run --label nightly -- bash -c 'make && make check'`.

## Options worth knowing

| Option | When |
|---|---|
| `--lock phone` | Only one command may use the thing at a time: a phone, a simulator, a port, a test database. Everyone has to use the same name, so look for one in the project's instructions first |
| `--label NAME` | The command line says little (`bash -c …`). The label names the command in the status and in its history, so keep it the same from run to run, and never put a secret in it |
| `--timeout 10m` | Give up waiting after so long and exit with 75, without running |

## While it waits

- **Run it in the background** if your shell tool has a time limit. The wait counts against that limit, and a
  limit that hits kills the command.
- `evenkeel: waiting for a slot: position 2 …` means that it waits its turn. Let it. Do not start it again, do
  not run it without evenkeel, and do not stop the command it waits for: that one belongs to somebody else.
- To see when it will start, ask the `status` tool, or run `evenkeel status`. Before you start something long,
  the `estimate` tool (`evenkeel estimate -- COMMAND`) says how long it usually takes.

## What its messages mean

| Message | What to do |
|---|---|
| `… was slow: it took …, usually …` | The run is over, and this says why it took long. It is no fault in the code. See the skill `slow-builds` |
| A line that says the run goes outside the queue, or is unbudgeted | evenkeel itself has a problem. The command still runs. Tell the user, and run `evenkeel doctor` |
| `… pid N has kept the queue to itself for …` | Another evenkeel was stopped at the wrong moment, and everybody waits for it. Tell the user. Do not end that process yourself |
| `memory stop 1 of 3 …` | Only for commands marked as safe to run again: evenkeel stopped this one to protect the machine and starts it again by itself. Do not run it again, and do not change code for it |

A test that failed on a timeout while other heavy commands ran is not yet a broken test. Run it once more
before you look for the cause in the code.

## Leave to the user

- Jumping the queue (`evenkeel start`, `evenkeel move`), and cancelling or stopping a run you did not start.
- Keeping a command out of the queue with `EVENKEEL_HOOK=off`.
- Changing the mode or the configuration. The skill `queue-setup` describes both.
