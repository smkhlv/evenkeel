# evenkeel for coding agents

A plugin for Claude Code. It needs the program `evenkeel` on the same machine; `evenkeel setup --apply` writes
these files and installs them.

| Part | What it does |
|---|---|
| Hook, `evenkeel hook` | Before each shell command: when it is a heavy build or test run, puts `evenkeel run --` in front of it, so that it waits for its turn. It changes nothing else, approves nothing and refuses nothing |
| MCP server, `evenkeel mcp` | Four tools that only read: `status`, `estimate`, `runs`, `free` |
| Skill `heavy-commands` | How to run builds and tests through the queue, and what evenkeel's messages mean |
| Skill `slow-builds` | How to find out why a build or the machine is slow |
| Skill `queue-setup` | How to install, configure and remove evenkeel |

Both programs run on this machine as you, send nothing anywhere and need no key.

**Permission rules.** Claude Code checks your rules against the command as the hook returns it. Where one of
your deny or ask rules is about a command, the hook leaves that command as it is. A rule that allows
`./gradlew` does not cover `evenkeel run -- ./gradlew check`; add `Bash(evenkeel run -- ./gradlew *)`. Never
allow `Bash(evenkeel run *)`: it would allow every command there is.

**Other agents.** The skills follow the Agent Skills format, so an agent that reads such skills can use the
folders in `skills/` as they are. The MCP server is the command `evenkeel mcp`. For the hook they have the
paragraph that `evenkeel setup` prints.
