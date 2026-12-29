# evenkeel: the plan

**Status: draft of 2026-12-29, waits for the owner's OK. No evenkeel code yet: the tree is Robosled 1.2.0
as released, plus this file.**

evenkeel decides when heavy commands (builds, test runs) may start on one Mac shared by several coding
agents. It measures every run, learns from it, and says why a run was slow. It is a fork of
[Robosled](https://github.com/robosled/robosled) 1.2.0 (MIT).

Words used below:

- **Two slots**: today's queue, a script of the trial project. Two heavy commands run, the rest wait.
- **Need**: the memory a run is expected to reach. **Room**: the memory macOS can hand out without
  swapping, as Robosled counts it.
- **Linked daemon**: a process outside the command's process tree that works for it, such as Gradle's.
- **Time to result**: from the moment a command is asked for to its exit, waiting included.

## 1. What we measured first

On the owner's Mac (M1 Pro, 10 cores, 16 GB), 2026-12-29, unless another date is given.

| Question | Answer | What follows |
|---|---|---|
| Does the base work here? | Release build 42 s. 777 tests passed, 0 failed, 1 skipped, at a load average of 230 to 340 | The base is sound |
| What does it cost? | 2 MB of memory, 0.1 % of one core while a command runs, about 30 ms per start | Cheap enough for every heavy command |
| Does its starting rule suit this Mac? | **No.** It starts a command when the need fits the room, and reserves 4 GB for a command it does not know. The room was 1.9 to 3.6 GB in every sample (11:26 to 11:36), with builds and without | Two heavy builds would almost never run together. The rule has to change before evenkeel decides anything |
| One at a time, or two? | 4,333 past runs of 2 min and longer, replayed: mean time to result 11.1 min one at a time, **7.3 min two**, 11.3 min three | Start from two slots |
| What can a better order win? | With run times known exactly: 6.9 min instead of 7.3 | At most 6 %. Order is not where the time is |
| What do unusually slow runs cost? | Runs over 3 times their own usual: 57 h above usual, of 614 h | At most 9 % |
| Where is Gradle's memory? | Outside the command. After the builds three idle JVMs held 5.9 GB, 69 MB of it resident, the rest compressed or swapped out. iOS builds keep theirs in their own tree, up to 5.9 GB for one build | Count linked daemons, or every Gradle record is wrong |
| Can we see the links cheaply? | One kernel call returns every TCP socket with its process: 0.7 ms. On a live build it showed the client, its Gradle daemon and the Kotlin daemon behind it. A Kotlin daemon started by one Gradle daemon was working for another | Cheap enough for every second. A daemon that two runs use is counted once |
| Is the base's Python hook light? | 70 to 150 ms on every shell command of every agent | Ours is a subcommand of the binary |

The replay applies one measured slowdown to every command: `cargo xtask ci` took 6 min alone, 9 beside one
heavy build, 20 beside two. With a pair slowdown anywhere from 1.2 to 1.8 times, two at
once still beat one. The replay compares rules; its minutes are not a forecast.

## 2. Decisions

1. **Never worse than two slots.** evenkeel starts with today's rule. Memory, CPU and the model change a
   decision only where recorded runs show a gain.
2. **Measure first, decide later.** For the first days evenkeel only records, and writes down what it
   would have decided.
3. **The CLI starts commands, the MCP server answers questions.** Both use the same code.
4. **It never kills a command**, unless the configuration marks that command as safe to run again. (The
   base makes the caller choose on every run.)
5. **No raw command lines on disk.** A record holds a short label and salted hashes of the words: a command
   can carry a key or a password.
6. **No background service.** Each run measures itself, as in the base.
7. **Upstream stays reachable.** The history is kept and pushing to it is switched off. The rename is a
   script, so an upstream fix can go through the same script and apply here.
8. **Ideas from other tools, not their code** (admit, qex, CPUPlumber).

## 3. Stages

One stage is one session, on its own branch. A stage starts when the one before it met its "done when".

### Stage 1. Record everything, decide nothing

- [ ] **Test the hook first.** In a throwaway project, in the desktop app, auto mode: can a `PreToolUse`
      hook put `evenkeel run --` in front of a command? The Claude Code docs say auto mode may refuse a
      command changed after its review. If it does, the hook refuses once and offers the wrapped command,
      as the base does: that works everywhere and costs the agent one more turn.
- [ ] **Make the repository ours.**
      - Cut the remote pool (`crates/robosled/src/cmd/pool/`, its tests, `[pool]`), the site, the evidence,
        the release workflows and the installer. About 47,600 of 56,200 lines of Rust stay.
      - Rename with `scripts/rename-from-upstream.sh`: crates, binary, `EVENKEEL_*`, state and config
        folders.
      - Add `AGENTS.md`, and take `/AGENTS.md` out of `.gitignore`: the base ignores it, so ours would
        silently stay out of git.
      - Keep Robosled's copyright notice in `LICENSE`.
- [ ] **Count linked daemons.** Read the sockets in `crates/robosled-sys/src/proc_darwin.rs`, add the
      processes in `Sampler::tree` (`crates/robosled-core/src/memsample.rs`). Known daemon names only, the
      same user only, followed from daemon to daemon; a shared one belongs to the oldest run.
- [ ] **Record what learning needs.** `RunRecord` (`store/runlog.rs`) already has the memory peak, CPU time,
      waiting and running time. Add: hashed words, worktree, the daemons' part of the peak, room, swap,
      pressure and CPU load at the start, which runs went on beside it and for how long, how many compiler
      processes it started, a fingerprint of the files.
- [ ] **Shadow mode**, `evenkeel run --shadow`: starts the command at once and writes what the queue would
      have decided.
- [ ] **Plug it in.** One file changes in the trial project, its slot script (own branch):
      the slots decide as today, the command starts through `evenkeel run --shadow` when the binary
      answers. It passes a label of its own: iOS builds arrive as `bash -c …`, which the base would name
      `bash`.

**Done when** 200 runs of 2 min and longer are recorded (3 to 4 days at the present 62 a day), a Gradle
run's recorded peak is within 10 % of an independent measurement, and no command failed or changed its exit
code because of evenkeel.

**Stop point.** If memory, CPU and neighbours do not explain why runs slow down, the clever rule is dropped,
and stage 2 brings only locks, the failure ladder and the hook.

### Stage 2. Take over the queue

- [ ] **Replay.** `evenkeel replay` runs the recorded days through the same decision function the live queue
      uses (`engine/decide/`), so a rule is tried in seconds and without risk. Candidates, each built on the
      one before:
      1. two slots, as today;
      2. the second heavy run waits if both would outgrow the memory and swap is already growing;
      3. a third may start if it is light on both CPU and memory;
      4. the model picks who goes next.

      A step stays only if it cuts the mean time to result by 5 % and adds no minutes in which the running
      commands together outgrow the memory.
- [ ] **Locks.** `--lock phone`, `--lock simulator`, `--lock stack`: one holder each. A run that waits only
      for a lock lets others pass.
- [ ] **Failure ladder** (section 4).
- [ ] **One switch for the whole Mac**, `evenkeel mode shadow|decide`. It works for every worktree that has
      the stage 1 script. Going back is the same switch.
- [ ] **The hook**, `evenkeel hook`, for heavy commands that bypass the queue today: 5 of 51 h since
      24 December counting runs from 2 min, 13 of 65 h counting from 20 s.
- [ ] **Move the kill storm and full-disk tests from Go to Rust**, then delete the Go suite (Go is not
      installed here, so it has not been run).

**Done when** three working days on `decide` are no slower for the same commands than the shadow days, no
command was lost, and every step of the failure ladder has a test that breaks it on purpose.

### Stage 3. What the others do not have

Each part has a ceiling we measured, or a check that comes before its code.

| Part | Can win at most | Build it if |
|---|---|---|
| **Why was it slow?** One line after a run far over its usual: beside what it ran, swapping, more compiled than usual, 510,000 files in `target` | 9 % of hours | Yes, first |
| **Model** (section 5) | 6 % by order; more by choosing what runs together and letting light commands past the queue | It beats the label's own history on the latest 500 runs |
| **Freeing memory** | Unknown. The idle JVMs are almost wholly swapped out, so stopping them may give back swap and little room | Stopping them returns 1 GB of room or stops swap growth. First try Gradle's own idle timeout, 3 h by default and not set here |
| **Joining a run already going** | 16 % of hours, counting every repeat within an hour | Identical runs at the same moment take 5 % of recorded hours |
| **MCP**: what runs, why am I waiting, what can be freed, how long does this usually take | Agents stop guessing | The same answers exist in the CLI |

### Stage 4. Is it better?

One night, one set of real commands (core gate, Gradle check, iOS build, backend tests) at fixed commits,
started at the intervals of a recorded day. Three ways, three times each, in rotating order: two slots, plain
Robosled, evenkeel.

We compare the mean and the slowest tenth of time to result, pages swapped in per minute, swap growth, and
failures.

**evenkeel stays** if, against the better of the other two, it either cuts the mean time to result by 10 %,
or is no slower and halves the swapping; in both cases with no failure of its own. Otherwise we go back to
the better one. Publishing is decided after that.

## 4. When evenkeel itself breaks

Starting everything at once is what overloads the Mac, so protection is given up one step at a time.

| Broken | What happens | How it is tested |
|---|---|---|
| History or model | The queue works, needs are taken with a margin | Damaged and empty files |
| Queue state | Heavy commands go one at a time through a kernel lock in another folder. The base starts them all (`cmd/run/failopen.rs`) | Damaged state, full disk, a holder killed mid-run |
| That lock too | Below critical memory pressure: start. Critical: wait up to 10 min, then start | Unwritable folder, pressure set by a test hook |
| evenkeel does not start | The script runs the command itself, and only if evenkeel had not started it | Binary missing, crashing, hanging |

Every such start is named in the command's output and in the log. Three in a row show a notification.

## 5. Learning

- **What it predicts**: memory peak, CPU time, run time, and how much two runs slow each other.
- **From what**: the label's past runs, the words of the command, the worktree and the time since its last
  run there, what else is running, room and swap at the start.
- **First model**: linear, refitted from the latest 5,000 records when a run ends. On 7,827 past runs it had
  not seen, it let 45 % of light commands past the queue with 2 % of heavy ones slipping through; the median
  of past runs managed 2 %.
- **Challengers**: trees and a small neural net, scored on the same records by `evenkeel learn --compare`. One
  replaces the linear model if it wins on three weekly checks in a row.
- **Memory is never guessed low**: the need is at least the 90th percentile of the label's own peaks.
- **No language model inside.** When evenkeel cannot explain a slow run, it hands the facts to the agent.

## 6. Not now

Other machines, Linux (the code stays, untested), a graphical interface, publishing, following upstream
releases, killing or pausing programs evenkeel did not start (idle build daemons aside, if stage 3 proves
them worth it).
