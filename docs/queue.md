# How the queue decides

This page explains the rules. [`PROTOCOL.md`](../PROTOCOL.md) defines them exactly, in sections 12 to 14 and 20.

## The rule

At most two **heavy** commands run at once, and the rest wait their turn, first come, first served. Two is the
default; `slots` changes it.

- **A light command takes no slot and waits for nobody.** Light means that evenkeel expects it to be short and
  small ([how it knows](#how-it-learns)). A command it does not know is heavy.
- **Nothing heavy starts beside another heavy command while macOS calls the memory pressure critical.** With no
  slot taken the next one starts whatever the memory is, so the queue never stands still.
- **Free memory decides nothing else.** On the Mac this was built for, 1.9 to 3.6 GB were free at every look,
  with builds running and without. A rule that waits until a build's whole need is free would run one build at a
  time there, and by the replay of its history that is slower than two.

`evenkeel status` shows who runs, who waits, for what, and when each can expect to start.

## Locks

Some things only one command may use at a time: a phone, a simulator, a port, a test database.

```sh
evenkeel run --lock simulator -- ./scripts/ui-tests.sh
```

A lock is just a name, and everybody has to use the same one. A command that waits for a lock lets the others
pass meanwhile. It takes all its locks at once, so two commands never wait for each other. When the command ends,
however it ends, its locks are free.

To give a command its lock once and for all, name it in `~/.config/evenkeel/needs.toml` under its label, which
`evenkeel runs` shows:

```toml
[needs."ui-tests.sh@app"]
lock = "simulator"
```

## What you can change

In `~/.config/evenkeel/config.toml`, read afresh by every run:

```toml
[queue]
rule = "slots"
slots = 2
guard = false
small = false
```

| Key | What it does |
|---|---|
| `slots` | How many heavy commands run at once |
| `guard` | `true`: the next one also waits while the machine is losing time to memory and the need is over what is free |
| `small` | `true`: a long command that uses at most one core and 1 GB takes no slot |
| `rule` | `"memory"` is Robosled's rule: a command starts once the memory it needs is free, and `slots`, `guard` and `small` do not apply. For a machine with memory to spare |

Do not guess at them: [`evenkeel replay`](#is-another-rule-better) tries them on your own runs.

## Recording without deciding

```sh
evenkeel mode shadow   # every command starts at once
evenkeel mode decide   # the queue decides
```

In shadow evenkeel measures every run and writes down what the queue would have done, and nobody waits. That is
how to begin: a few days of records say whether the rule suits the machine. The switch holds for every agent and
project on it, and takes effect with the next command.

A script with a queue of its own says how long a command has waited there: `evenkeel run --queued 90s -- make`. That
wait counts in `runs`, `stats` and `report`, so the days before and after the switch can be compared.

## How it learns

Every run leaves a line in a log: how long it waited and ran, its memory and CPU time, what else went on. From the
latest 5,000 lines a small linear model learns, on this machine and in under half a second, how long a command
will take. It goes by the command's label and words, its worktree, how long it took there before, and what runs
beside it. A launcher before a command makes no difference: `timeout 600 cargo test` is `cargo test`.

Two things use the forecast: who is light, and the times that `evenkeel status` and `evenkeel estimate` give. It
does not decide who goes first among heavy commands. Replayed on one Mac's history, knowing every length exactly would
bring their results 19 to 38 % sooner, but an order by the model's forecasts brought them between 1 % sooner and 5 %
later. The model tells short from long well, and long from longer badly.

A command that takes longer than foretold does not end the next moment. On one Mac, half of those went on for at least
half as long as they had already run, so whoever waits is never told less than that.

**Calling a long command light is the costly mistake**, so a light command has to pass three tests:

- It is expected to take under 30 seconds.
- The model is tried on runs it had not seen. If more than 2 % of those that took two minutes or more would have
  got past, the bound goes down until they would not.
- A command of the same form has worked at least 3 times, and most of the last ten were short. The form is the
  command without its values: `cargo test -p one` and `cargo test -p two` share one, `cargo test --workspace` has
  another. So a hundred quick tests of one crate say nothing of `cargo test --workspace`.

Now and then a long one still gets past, and runs beside the two. It has the form of quick ones and differs from them
only in a value or in its folder: the tests of one crate that take ten times as long as those of the others, or
`npx vitest run src` after many runs of `npx vitest run src/a.test.ts`. Once it has been recorded a time or two, it is
heavy.

Until there are 300 runs, 50 of them that long, history decides alone, and more strictly. A command is light when
it has worked at least 5 times with the very same words, and nine of ten of those runs took under 30 seconds and
2 GB. Five quick runs of `cargo test -p one` say nothing of `cargo test`, and five that did not compile say nothing
at all.

Once a week boosted trees and a small neural network are tried beside the linear model on the same runs. One that
is better three times in a row takes over. `evenkeel learn --compare` shows where they stand. On one Mac's history
of 15,006 builds and test runs, 2,000 of them foretold from the 5,000 before:

| | Half of the forecasts are within | Runs under 30 s let past | Runs of 2 min and more let past |
|---|---|---|---|
| History alone | 2.3 times | 5 % | 0 % |
| Linear model | 2.0 times | 30 % | 2 % |
| Boosted trees | 2.0 times | 33 % | 2 % |
| Neural network | 1.9 times | 32 % | 1 % |

## Is another rule better?

```sh
evenkeel replay
```

It plays the recorded runs again with one, two and three slots, with `guard` and `small`, and under the memory
rule. How much runs slow each other comes from the records too, with the range they leave open. It recommends a
change only when all of this holds:

- there are at least 200 runs of two minutes or more;
- a long run's result comes at least 5 % sooner at the likely slowdown, and no later at either end of the range;
- more than half of the memory is not in use for longer than now.

A replay compares rules. Its minutes are no forecast, and a rule that wins there still has to win on the machine.

## Out of turn

These are for people. An agent should ask first: the queue belongs to everybody.

| Command | What it does |
|---|---|
| `evenkeel move <id> --first` | Lets a waiting command go first; also `--last`, `--before`, `--after` |
| `evenkeel start <id>` | Starts a waiting command now, whatever runs |
| `evenkeel cancel <id>` | Takes a waiting command out; it exits with 75 |
| `evenkeel quiet <id>` | While this command runs, no other starts: for a measurement |
| `evenkeel stop <id>` | Ends a running command: it gets a SIGTERM, as from `kill`, and so does what it had started and leaves behind |

`evenkeel status` shows the ids. A daemon that the command had set apart goes on after a `stop`, which says so when it
keeps the command's hold, and how to find it.

## When memory runs out

evenkeel stops nothing by itself. Only a command that somebody marked as safe to run again, with `--restart=yes`
or `restart = true` in `needs.toml`, may be stopped when the machine loses much of its time to memory. The newest
goes first, waits, and runs again from the start; after the third time evenkeel gives up and says so. Mark tests
and builds, never something that changes the world outside its own output. A command so marked that you start with
`&` at a terminal cannot read from it later, not even after `fg`.

## When evenkeel itself breaks

Letting everything start at once is what overloads a machine. So a broken queue gives its protection up one step
at a time:

| Broken | What happens |
|---|---|
| The history or the model | The queue works. Every command it knows nothing of is heavy |
| The state directory: damaged, unwritable, the disk full | Heavy commands, and those with a `--lock`, go one at a time, through a lock in a folder beside it. The other light ones start at once |
| That folder too | A command starts, but waits up to 10 minutes while the memory pressure is critical |
| The program does not start | A script that calls it as shown in [agent-setup.md](agent-setup.md#a-script-of-the-projects) runs the command itself when evenkeel is missing |

Commands that already ran when it broke go on, and nobody waits for them: for so long there can be one heavy
command more than the slots, and a lock in use twice.

Each such start says so in the command's output, and the third in a row shows a notification on macOS.
`evenkeel doctor` says what is wrong. With `--strict` a command refuses instead, with status 75.

## Where a run's memory is counted

A run's memory is that of its whole process tree, read every second. Gradle and Kotlin do their work in daemons
outside that tree; evenkeel follows the connection from the Gradle client to its daemon and on to the Kotlin
daemon, and counts them in while they work for the run. A daemon that two runs use is counted once. On macOS only.

Containers are the exception: Docker's virtual machine belongs to no run. `evenkeel status --docker` shows it.
