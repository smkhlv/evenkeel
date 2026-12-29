---
name: slow-builds
description: Find out why a build, a test run or the whole machine is slow, from evenkeel's records of every heavy run. Use when a command took far longer than usual, tests time out only sometimes, the machine is short of memory or swaps, or the user asks what slows it down or what can be closed.
---

# Why is it slow?

evenkeel records how long every heavy run took, what it used and what ran beside it. Look there before you
look for the cause in the code.

## 1. Was it slow at all?

Ask the `runs` tool, or run:

```sh
evenkeel runs --last 20
evenkeel runs --label 'gradlew check@app' --last 20
```

A run counts as slow when it took three times as long as the middle one of the last ten like it, and at least
two minutes more. Under a slow run stands why:

| It says | What it means | What helps |
|---|---|---|
| it had more to do | It used far more CPU time than usual: more was rebuilt | See what changed since the last run: a file that much depends on, other build flags or features, another compiler version, a cleaned output folder. Building the same project in turn with two sets of flags rebuilds it each time |
| heavy runs went on beside it | The machine did several things at once | Nothing in the code. To time something, run it when `status` shows no other run |
| other programs kept N cores busy | Something outside the queue was at work | `free` lists the large programs, `top -o cpu` the busy ones |
| the machine was short of memory | Memory was being compressed and swapped | `free`, then step 3 |
| nothing recorded explains it | It waited for something: a lock another build holds, the network, a slow disk | Look in its output for a line such as cargo's `Blocking waiting for file lock`, and for downloads |

After any run of two minutes or more evenkeel may also name a build folder that holds very many files. Every new
program in such a folder, each test binary for one, starts slowly: with half a million files it took 30 seconds and
more. `cargo clean` empties it. The next build then starts from nothing, so ask the user first.

## 2. Is something wrong now?

`status` shows what runs, who waits, for what, and how much memory is free. One command that holds a slot for
hours is often a server or a watcher that somebody ran through the queue: tell the user.

## 3. Short of memory

Ask the `free` tool, or run `evenkeel free`. It lists build daemons nobody works with, booted simulators and
the largest programs, and how to stop each.

- **Stop only what you started yourself.** For everything else, tell the user what holds how much and let them
  decide. Another agent may be about to use that simulator.
- Sizes count memory that is already compressed or swapped out, so stopping a program gives back less than its
  size. In one measurement idle Gradle daemons gave back about half.

## 4. Over days

`evenkeel report --days 7` sums up the runs, the waits and the slow ones by cause. If most slow runs had heavy
runs beside them, the number of slots may be wrong: `evenkeel replay` plays the recorded days with one, two
and three. The skill `queue-setup` says how to change it.
