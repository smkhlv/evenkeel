# Contributing

Thanks for helping. evenkeel is not published yet, so for now a change goes to the person you have it from. For
anything larger than a fix, talk about the design before you write the code. Security problems go through
[SECURITY.md](SECURITY.md), never through a public issue.

evenkeel is MIT licensed ([LICENSE](LICENSE)), and contributions are taken under the same licence. No contributor
agreement and no sign-off line is needed.

## Where to start

- **A bug report** gives `evenkeel version`, the system, and the smallest sequence of commands that shows it.
  `evenkeel doctor` and the lines that `evenkeel run` printed help most.
- **"My command was slow" or "it waited too long"** is worth a report too. Add what `evenkeel runs` and
  `evenkeel replay` say. Read both first: labels carry the names of your projects.
- **To read the code**, take the map in [AGENTS.md](AGENTS.md), then
  [How the queue decides](docs/queue.md).

## Ground rules

- **The protocol comes first.** [`PROTOCOL.md`](PROTOCOL.md) says what is on disk and who may do what, exactly enough to
  write another client. A change to either changes `PROTOCOL.md` in the same commit, with its contract inventory
  (section 2), and is named in [`CHANGELOG.md`](CHANGELOG.md).
- **A rule of the queue needs a replay.** `evenkeel replay` runs recorded days through the function that the live queue uses.
  Show what your change does to the time until a result, and to how long memory is over its half. A rule that only
  sounds better stays out.
- **No new dependencies** without a word first. A changed one updates `Cargo.lock` and `fuzz/Cargo.lock`, passes
  `cargo deny check` ([`deny.toml`](deny.toml)), and makes [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md) anew
  ([below](#test)).
- **Nothing leaves the machine.** evenkeel opens no network connection and sends nothing anywhere. It writes to its own
  folders alone. What it keeps never holds an environment, nor a command line beyond the label.
- **Protection is given up one step at a time.** An error inside evenkeel never keeps a command from running, and never
  starts all of them at once ([the ladder](docs/queue.md#when-evenkeel-itself-breaks)).
- **The library crates stay quiet.** `evenkeel-core` and `evenkeel-sys` print nothing and choose no exit status. The engine
  never decides by itself to start a command outside the queue. All of that is the `evenkeel` crate's.
- **One crate holds `unsafe`.** `evenkeel-sys` wraps the system calls, and each `unsafe` block there says in a `SAFETY:`
  comment why it holds. The other crates forbid it.
- **English** in prose, comments and messages.

## Build

The toolchain is the one that [`rust-toolchain.toml`](rust-toolchain.toml) names. `rustup` installs it, and cargo picks
it up only when started inside this repository.

```sh
cargo build --release --locked      # target/release/evenkeel
```

## Test

Before a change is done, all of these pass:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --workspace --all-targets --locked --features evenkeel/testhooks -- -D warnings
cargo test --workspace --locked
cargo test --workspace --locked --features evenkeel/testhooks
cargo deny check bans licenses sources
python3 -I scripts/licenses.py | diff - THIRD_PARTY_LICENSES.md
```

A failed `diff` means that the list is out of date: `python3 -I scripts/licenses.py > THIRD_PARTY_LICENSES.md`.

- **A test of a rule names the change that turns it red.** Invert a comparison, drop a check, skip an unlock: make
  that one change, see the test fail for this reason and no other, and take the change back. A test that nobody has
  seen fail proves nothing.
- **Test hooks.** The feature `testhooks` compiles in pause points, a clock offset, made-up readings of the machine and the other
  substitutes of `crates/evenkeel-core/src/hooks.rs`. They read `EVENKEEL_TESTHOOK_*` variables. A release build has none of
  them, so that no repository and no agent can reach them through the environment:

  ```sh
  grep -c EVENKEEL_TESTHOOK target/release/evenkeel     # must print 0
  ```

- **Real processes.** `crates/evenkeel/tests/` starts the program itself. The files named `conform_*.rs` follow
  `PROTOCOL.md` through whole traces and read the state directory by a reader of their own, not through evenkeel.
- **Documents are tested too.** `tests/repo.rs` checks that links lead somewhere, that every command and option shown
  exists, that every configuration shown is read, and that no file names a folder of somebody's computer.
- **Fuzzing.** [`fuzz/`](fuzz) has a target for each parser of what another process, an older version, an agent or a person
  writes. They need `cargo-fuzz`:

  ```sh
  mkdir -p fuzz/corpus/hook
  RUSTC_BOOTSTRAP=1 cargo fuzz run -s none hook fuzz/corpus/hook fuzz/seeds/hook -- -max_total_time=60
  ```

  `RUSTC_BOOTSTRAP=1` spares you a nightly toolchain. `-s none` is for macOS, where the address sanitizer does not link; leave
  it out on Linux. An input that fails becomes a case of a unit test beside the parser.

### Never test on your own queue

`EVENKEEL_STATE_DIR`, an absolute path, gives a queue of its own and moves the configuration there:

```sh
EVENKEEL_STATE_DIR="$(mktemp -d)/state" ./target/release/evenkeel run -- sh -c 'echo "$EVENKEEL_HOLD"'
```

### Trying the plugin

`evenkeel setup --apply` writes the plugin that the program carries and installs it in Claude Code. To try it away from
your own settings, give Claude Code a folder of its own with `CLAUDE_CONFIG_DIR`, and evenkeel one with
`EVENKEEL_STATE_DIR`. `evenkeel hook --try 'COMMAND'` shows what the hook makes of a command without either.

## Taking a fix from Robosled

evenkeel began as Robosled 1.2.0 with every name changed by a script. The same script brings later fixes over:

```sh
git fetch upstream --tags
scripts/from-upstream.py patch v1.2.0 v1.2.1 | git apply --3way
```

`patch` takes paths as well, to bring over one part. It leaves out files that evenkeel no longer has, and names new
ones. Read the result before you commit it: the queue's rules, the labels and the hook have moved on here. Say in the
commit which upstream commits it holds.

Pushing to `upstream` is switched off in the owner's copy. A fix that Robosled needs as well goes to them as a pull
request of its own, in their names.

## A change to hand over

Say what changed and why, the commands you ran with what they printed, and for each new rule the change that turns its
test red. Add a line to the unreleased part of [`CHANGELOG.md`](CHANGELOG.md) for anything a user or the author of another
client would notice.

The version stands in `Cargo.toml` in three places and in `plugin/.claude-plugin/plugin.json`. A test keeps them the
same.

## Before the first release

evenkeel has no releases and no build server yet. Before it is published:

- give [SECURITY.md](SECURITY.md) a private address for reports;
- go through [`docs/plan.md`](docs/plan.md), which names the owner's own projects;
- choose where the repository lives, and add that address to `Cargo.toml` and the plugin;
- run the tests on Linux, or say that Linux is not supported.
