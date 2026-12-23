# tapeh auto: let Claude do it, then check

> **Costs money.** `tapeh auto` runs a real Claude Code session on your Claude Code login and
> spends from your plan or account. `--max-budget-usd` (default 2) and `--max-turns` (default 40)
> cap one run; start low. `tapeh eval` runs one session per task.

```sh
tapeh auto show.tapeh.json --goal "Trim the dead air, even out the two voices, duck the bed" \
    --preset podcast-clean --max-budget-usd 0.5 --max-turns 20
```

## What it starts

`tapeh auto` writes a temporary MCP config (`.tapeh/auto-<run>.mcp.json`) that runs this `tapeh` as
`mcp <project> --auto-mode`, then starts headless Claude Code with the prompt (preset, your goal,
the checks, the working method) on stdin:

```sh
claude -p --output-format stream-json --verbose --mcp-config <file> --strict-mcp-config \
  --tools "" --allowedTools "mcp__tapeh__*" --permission-mode dontAsk --permission-prompts none \
  --restricted --max-turns <n> --max-budget-usd <x> [--model <m>]
```

Claude gets the tapeh tools and nothing else: `--tools ""` removes every built-in tool (Bash,
Edit, Read, web, ...), `--strict-mcp-config` drops other MCP servers (and claude.ai connectors
are turned off in its environment), `--allowedTools` pre-approves the tapeh tools, `dontAsk`
refuses anything else, and `--restricted` ignores settings files so no allow rules or hooks leak
in. A call to any other tool is still reported (`tool_violations`). Claude's stream-json events
go to `.tapeh/auto-log.jsonl` (appended, one run id per run, timestamps), and a compact view
(tool calls and short results) to stderr.

## Model and effort

`tapeh auto` pins neither. Because `--restricted` ignores settings files, a
model or effort level saved in Claude Code doesn't apply here: without flags you get Claude Code's
defaults. Set them per run:

```sh
tapeh auto show.tapeh.json --goal "..." --model claude-opus-5-6 --claude-arg=--effort --claude-arg=medium
```

Claude Opus 5.6 needs Claude Code 2.1.354 or later (`claude update`); in older versions the `opus`
alias means an earlier Opus. Its default effort is `medium`, and a level doesn't mean the same amount
of thinking as on Opus 5.5, so compare levels, `low` included, with `tapeh eval` and the same flags
before settling on one. The environment is passed on to `claude`, so `ANTHROPIC_MODEL` still applies
when `--model` isn't given, and `CLAUDE_CODE_EFFORT_LEVEL` overrides `--effort`.

## What it checks

After Claude stops, **tapehand verifies the goal itself** (it never reads Claude's claims):

| Preset | Checks |
|---|---|
| `podcast-clean` | master −16 LUFS integrated ±0.5 LU; true-peak ≤ −1 dBTP; `detect silence` finds no silence of 1.5 s or more in the voice tracks; voice tracks within 3 LU of each other (after inserts and fader); an unmuted music track measurably ducked by ≥ 4 dB while someone speaks (rendered with and without it, compared over the voices' activity) |
| `music-balance` | master −14 LUFS ±0.5 LU; true-peak ≤ −1 dBTP; every unmuted track at most 6 LU above and 12 LU below the median track (a heuristic for "nothing sticks out, nothing is buried") |
| `video-mix` | master −14 LUFS ±0.5 LU (the level YouTube plays at); true-peak ≤ −1 dBTP; the program length is fixed, and still what it was at the start if it was set then; no new ripple cuts; every unmuted voice track goes through a `broadcast` insert; voice tracks within 3 LU of each other; an unmuted music track ducked by ≥ 6 dB in the voice band while someone speaks |

For `video-mix`, set the length before the run (`tapeh master --length`); otherwise put it in the goal.

## What waits for you

Then it lists the calls the gate queued. On a terminal it asks y/n for each and runs the approved
ones through the same op code as the CLI, then verifies again; without a terminal (scripts, CI)
they stay as [requests](mcp.md#what-waits-for-you) and are listed with the `tapeh approve` command that runs each; it can be pasted into
PowerShell, cmd and Bash. A held `undo` is dropped either way. `--yes`
turns the gate off. Exit code 0 when every check passes, 5 when one fails. `--json` prints the
report (checks with their measurements, Claude's result with turns and cost, approvals, pending
calls). Other flags: `--model`, `--max-cut-seconds`, `--max-cut-total-seconds`, `--claude-bin`
(or `TAPEH_CLAUDE_BIN`), `--claude-arg` (extra arguments for claude), `--timeout-minutes` (default 60), `--plugins` (Claude may
use the installed [plugins](plugins.md); a project that has some needs it). There is no `--allow-paths`: the recordings have to be in
the project's folder.
