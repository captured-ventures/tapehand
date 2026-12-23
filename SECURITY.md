# Security

## Reporting a problem

Please report it privately: on the repository's **Security** tab, choose **Report a vulnerability**. Don't open a public
issue. Say which version (`tapeh --version`) and system it is, and how to make it happen; a small project file helps.

Fixes go into the latest release.

## What tapehand promises

These are the lines it holds. A way across one of them is a security problem:

- **Agents stay in the project's folder.** `tapeh mcp` and `tapeh auto` refuse paths outside it. Only you can allow another folder, with
  `--allow-paths` for `tapeh mcp` or `tapeh approve`. A project file can't name audio outside its own folder either.
- **Agents run no plugins** unless you started them with `--plugins`. What you approve with `tapeh approve` runs like a command of your
  own, with the plugins the project uses.
- **A project can only use plugins you installed.** It names them by id. It can't bring one along or say where to load it from.
- **`tapeh auto` and `tapeh mcp --auto-mode` wait for you** before the final render and long cuts, unless you said `--yes`. The server
  enforces this, not the prompt. What waits is checked again when you approve it, so an edited list can't reach outside the project's
  folder or replace a file the project needs.
- **A project, audio or preset file** can't make `tapeh` run code, however it is made.

## What it can't promise

- **A plugin is somebody else's native code, with your user's rights.** It runs in a process of its own so that a crash doesn't lose
  your render. That is not a sandbox.
- **An agent with other tools,** such as a shell, can do whatever those allow, running `tapeh approve` included. The limits above are on tapehand's own tools.
- **The install scripts find a damaged download, not a forged one.** The checksum comes from the same release as the archive, and the
  programs aren't signed.
- **Links are followed.** A symbolic link inside the project's folder can lead out of it.
- **On the command line, `tapeh` does what you type,** with any path. One exception: a render doesn't replace a file its project needs, or another
  project.
