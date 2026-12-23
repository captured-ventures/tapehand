# The MCP server

`tapeh mcp <project>` serves one project over stdio (MCP, built on the official Rust SDK `rmcp`).
Every op in the registry is a tool with the same name (`add-track`, `edit`, `render`, ...), the
op's description and its argument schema; ops that write also take `dry_run`. Read ops are marked
read-only, destructive ops (`edit`, `remove-track`, `undo`, `render`) destructive. A tool returns
the same JSON as `tapeh <op> --json`; a failure is a tool error carrying the exit-code class
(`{"error": {"code": 2|3|4, "kind", "message"}}`). Paths are relative to the project directory,
and any argument that would reach outside it is refused unless it is under `--allow-paths <dir>`.
Resources: `tapeh://project` (the project file) and `tapeh://render/latest` (the report of this server's last render). stdout carries only the
protocol; logs go to stderr.

## Connecting it to Claude Code

Add it to Claude Code (the project path is fixed per server, so use an absolute path, or a path
relative to where Claude Code starts):

```sh
claude mcp add tapeh -- tapeh mcp /path/to/show.tapeh.json --auto-mode   # full renders and long cuts wait for you, see below
claude mcp add tapeh -- tapeh mcp /path/to/show.tapeh.json               # nothing waits
claude mcp add -s project tapeh -- tapeh mcp show.tapeh.json             # writes .mcp.json for the repo
```

In PowerShell, write `"--"` with the quotes when a flag like `--auto-mode` follows. If `claude` is a script there, as after an
npm install, PowerShell drops a bare `--`, and `claude` takes the flag for one of its own: `unknown option '--auto-mode'`.

Or write `.mcp.json` yourself:

```json
{ "mcpServers": { "tapeh": { "type": "stdio", "command": "tapeh", "args": ["mcp", "show.tapeh.json"] } } }
```

The tools then appear as `mcp__tapeh__info`, `mcp__tapeh__edit`, and so on.

## What waits for you

This is the approval gate. With `--auto-mode` (what `tapeh auto` uses) and without `--yes`, these calls
are not run:

- `full_render`: a `render` without `range`, or with a `range` covering 90% or more of the
  program or longer than `--max-preview-seconds` (default 120). Shorter previews run.
- `long_cut`: a call that would newly cut a region longer than `--max-cut-seconds` (default 30;
  each contiguous region removed from the timeline, in source time, clipped to the longest track:
  `edit cut`, `edit keep_only`, an `undo` that restores a cut; a cut next to earlier ones counts
  with them).
- `cut_total`: a call that newly cuts something and would bring the material cut since the server
  started above `--max-cut-total-seconds` (default 120, summed over every region, so many short
  cuts are caught too; restoring material lowers the total).
- `replace_project`: `init` with `force` on the served project.

They return `{"status": "needs_approval", "pending_id": "p1", "op", "args", "kind", "reason",
...}` (not an error) and wait as a **request** in `<project dir>/.tapeh/pending.json`; asking again for the same call
doesn't add it twice. Dry runs are never gated.

You answer a request, during the session or after it:

```sh
tapeh requests show.tapeh.json       # what waits, why, and the commands to answer it
tapeh approve show.tapeh.json p1     # run it, and take it off the list
tapeh reject show.tapeh.json p1      # take it off without running it
```

`tapeh auto` also asks about them when its session ends (see [tapeh auto](auto.md)). With any other client nobody asks by itself, so the
agent is told to point you to `tapeh requests`.

An approved request goes through the same checks as a call from the agent: it can't leave the project's folder
or replace a file the project needs, even if the list was edited. A held `undo` is dropped, not run: it would undo a different
change by now. Ids are not used twice.

- With `tapeh approve` it otherwise runs like a command of yours, so with the project's plugins. `--allow-paths <dir>` allows another
  folder, as for the server. If the request fails, it stays on the list.
- At the end of `tapeh auto` it runs plugins only if `auto` was started with `--plugins`. If the request fails, it is off the list all
  the same.

`--yes` approves everything up front and turns the gate off. In any mode, a render may not overwrite a file the
project needs or another project (the same check as [on the command line](commands.md#what-a-render-may-replace)); a render creates
missing folders for an output inside the project directory.

## Plugins

Without `--plugins` the server runs none: there is no `plugins` tool, `insert` refuses kinds
`vst3` and `clap`, and a project that has such inserts can't be rendered until they are bypassed. See [Plugins](plugins.md).
