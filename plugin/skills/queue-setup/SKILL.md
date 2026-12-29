---
name: queue-setup
description: Install, check, configure and remove evenkeel, the queue for heavy commands. Use when the user asks to set it up or change it (how many builds run at once, only recording, locks for a phone or simulator, which commands count as heavy), or when `evenkeel doctor` reports a problem.
---

# Set up evenkeel

Every command here changes this machine for all agents and projects on it. Say what you are going to do, and do
it once the user agrees.

## Check first

```sh
evenkeel version
evenkeel doctor     # exit 0: fine; else it names what to fix
evenkeel mode       # shadow or decide
evenkeel status
```

## Install

evenkeel is one program. From a copy of its repository:

```sh
cargo build --release
install -m 755 target/release/evenkeel ~/.local/bin/evenkeel
evenkeel setup           # says what it would do, and changes nothing
evenkeel setup --apply   # installs the plugin for Claude Code
```

`setup` also prints a paragraph for the instructions file of any other agent, and the line that adds the MCP
server to it.

## Record first, then decide

```sh
evenkeel mode shadow   # every run starts at once; evenkeel records what the queue would have done
evenkeel mode decide   # the queue decides when a run starts
```

Start with `shadow` for a few days. `evenkeel replay` then plays the recorded runs with one, two and three slots
and under other rules, and says whether another rule would have been better. Going back is the same switch.

## Configuration: `~/.config/evenkeel/config.toml`

The file is read afresh by every run. All of it may be left out.

```toml
[queue]
rule = "slots"    # or "memory": a run starts once the memory it needs is free
slots = 2         # how many heavy runs go on at once
guard = false     # true: the next one also waits while the machine is short of memory
small = false     # true: a long run that uses little of the machine takes no slot

[hook]                                  # for the plugin's hook
heavy = ["just ci", "./scripts/test.sh"]  # commands of your own, by their first words
light = ["cargo check"]                 # leave these alone
```

With `rule = "slots"` a run that is known to be short takes no slot and waits for nobody.

## What one command needs: `~/.config/evenkeel/needs.toml`

One table for each label, as `evenkeel status` or `evenkeel runs` shows it:

```toml
[needs."test.sh@app"]
lock = "phone"    # only one run holds it at a time; several with commas: "phone, stack"
restart = true    # evenkeel may stop it when memory runs out, and runs it again from the start
```

Set `restart` only for a command that is safe to kill at any moment and run again: tests, builds, linters.
Never for one that changes anything outside its own output, such as a deploy, a migration or a push.

## Permission rules in Claude Code

The hook puts `evenkeel run --` in front of a command, and the rules are checked against the result. A rule that
allows `./gradlew` does not cover `evenkeel run -- ./gradlew check`: add `Bash(evenkeel run -- ./gradlew *)`.
Never allow `Bash(evenkeel run *)`, which would allow every command there is. Where a deny or ask rule is about a
command, the hook leaves that command alone.

## Take it out

```sh
evenkeel mode shadow                                  # stop deciding, at once
claude plugin uninstall evenkeel@evenkeel             # no hook, tools or skills
claude plugin marketplace remove evenkeel
```

Scripts that call `evenkeel run` need the program: change them before you delete it.
