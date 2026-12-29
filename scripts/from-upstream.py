#!/usr/bin/env python3
"""Upstream's changes under evenkeel's names.

evenkeel began as Robosled 1.2.0 with one mechanical rename. This script is that rename, so a fix
that upstream makes later can go through it and be applied here:

    git fetch upstream --tags
    scripts/from-upstream.py patch v1.2.0 v1.2.1 | git apply --3way

`patch A B [PATH...]` prints the difference between two upstream revisions under evenkeel's names,
for the files evenkeel still has; it lists a file new upstream on stderr. `tree REV` prints the id
of one revision's tree under those names. Both work on git's objects alone: nothing of upstream's
tree is written to disk, and none of its files is run or read as a configuration. The one program
started is this repository's own rustfmt, on one file's text at a time.

Kept as they are: the licences, which name their authors, and every address that belongs to
upstream (its repositories, its site, its packages). evenkeel owns no such address, so renaming one
would name somebody else's.
"""

import concurrent.futures
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# Files whose text stays.
AS_IT_IS = {"docs/plan.md", "scripts/from-upstream.py", "THIRD_PARTY_LICENSES.md"}
# What names upstream's own: whole URLs, repository slugs with what follows, installed packages.
UPSTREAMS = re.compile(
    rb"https?://[^\s\"'`<>)\]]*robosled[^\s\"'`<>)\]]*"
    rb"|\brobosled/(?:robosled-menubar|robosled|evidence|homebrew-tap|tap)\b(?:/[\w.\-/]*)?"
    rb"|\b(?:cargo|pipx|pip|uv tool|brew) install (?:--locked )?robosled\b(?:/[\w.\-/]*)?"
    rb"|\brobosled\.dev\b"
)
NAMES = ((b"robosled", b"evenkeel"), (b"Robosled", b"Evenkeel"), (b"ROBOSLED", b"EVENKEEL"))


def git(*args, data=None, env=None):
    return subprocess.run(
        ["git", *args], cwd=ROOT, input=data, env=env, check=True, stdout=subprocess.PIPE
    ).stdout


def renamed(text):
    """`text` with every name but upstream's own addresses renamed."""
    out, at = [], 0
    for m in UPSTREAMS.finditer(text):
        out += [plain(text[at : m.start()]), m.group()]
        at = m.end()
    return b"".join([*out, plain(text[at:])])


def plain(text):
    for old, new in NAMES:
        text = text.replace(old, new)
    return text


def formatted(text):
    """Rust source as this repository's rustfmt writes it: a new name can change an import's place."""
    cmd = ["rustfmt", "--edition", "2024", "--config-path", ROOT, "--quiet"]
    r = subprocess.run(cmd, cwd=ROOT, input=text, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    return r.stdout if r.returncode == 0 and r.stdout else text


def blob(entry):
    """The index line of one file of upstream's tree under its new name."""
    meta, path = entry.split(b"\t", 1)
    mode, kind, oid = meta.split()
    name = path.decode()
    new = path if name in AS_IT_IS else plain(path)
    # A link or a submodule is carried as it is: neither is text, and neither is followed.
    if kind == b"blob" and mode != b"120000" and name not in AS_IT_IS and not name.endswith("LICENSE"):
        text = git("cat-file", "blob", oid.decode())
        if b"\0" not in text and b"robosled" in text.lower():
            changed = renamed(text)
            if name.endswith(".rs"):
                changed = formatted(changed)
            if changed != text:
                oid = git("hash-object", "-w", "--stdin", data=changed).strip()
    return b"%s %s\t%s\0" % (mode, oid, new)


def tree(rev):
    entries = [e for e in git("ls-tree", "-r", "-z", f"{rev}^{{tree}}").split(b"\0") if e]
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        lines = list(pool.map(blob, entries))
    names = [line.split(b"\t", 1)[1] for line in lines]
    if len(set(names)) != len(names):
        sys.exit("from-upstream: two files would get one name")
    index = os.path.join(git("rev-parse", "--absolute-git-dir").strip().decode(), "from-upstream.index")
    env = {**os.environ, "GIT_INDEX_FILE": index}
    try:
        git("read-tree", "--empty", env=env)
        git("update-index", "-z", "--index-info", data=b"".join(lines), env=env)
        return git("write-tree", env=env).strip().decode()
    finally:
        if os.path.exists(index):
            os.remove(index)


def patch(old, new, paths):
    a, b = tree(old), tree(new)
    ours = set(git("ls-files", "-z", "--", *paths).split(b"\0"))
    changed = git("diff-tree", "-r", "-z", "--name-only", "--no-renames", a, b, "--", *paths)
    changed = [p for p in changed.split(b"\0") if p]
    for p in changed:
        if p not in ours:
            print(f"not here, left out: {p.decode()}", file=sys.stderr)
    kept = [p.decode() for p in changed if p in ours]
    if kept:
        sys.stdout.buffer.write(git("diff-tree", "-p", "--binary", "--full-index", a, b, "--", *kept))


def main(args):
    if len(args) == 2 and args[0] == "tree":
        print(tree(args[1]))
    elif len(args) >= 3 and args[0] == "patch":
        patch(args[1], args[2], args[3:])
    else:
        sys.exit("usage: scripts/from-upstream.py patch REV REV [PATH...] | tree REV")


if __name__ == "__main__":
    main(sys.argv[1:])
