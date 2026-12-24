# Working on tapehand

For agents and people who change the code. To *use* tapehand, read [README.md](README.md) and the manual in [docs/](docs).

tapehand mixes audio offline, driven by agents: a project file goes in, a WAV file comes out. The command is `tapeh`.
[docs/specs/tapehand.md](docs/specs/tapehand.md) records what was decided and why. Search it before you change how something
works; `§` in comments refers to it.

## Where things are

One operation is one function in `crates/ops`, with JSON in and out. The command line (`crates/cli`), the MCP server (`crates/mcp`) and
`tapeh auto` (`crates/agent`) all go through it, so a new operation appears in all of them. The sound is made in `crates/engine`, the
project file is defined in `crates/project`, and measuring is in `crates/analysis`. [docs/development.md](docs/development.md) shows how to add one and lists
the other crates.

`install/` has the scripts that install a release, and their tests. What they print is in `brand/install/installer-output.txt`, and the page
that offers them is next to it. `site/` puts both online, and makes the manual there out of `docs/*.md`.

## Checking a change

```sh
cargo test --workspace --locked                 # everything; minutes the first time
cargo test --locked -p tapehand-ops             # one crate
cargo build --release --locked
sh install/test.sh                              # the install scripts; on Windows: install\test.ps1
```

- Set `CARGO_PROFILE_TEST_OPT_LEVEL=2` and `CARGO_PROFILE_DEV_OPT_LEVEL=2`, as CI does. The tests go through minutes of audio and are
  very slow without.
- CI runs on Windows, Linux and macOS. Paths, line ends and the last digits of floating-point results differ between them.
- `crates/engine/tests/selftest.rs` runs the real-time engine and wants a machine that isn't busy.

## Rules

- **The same project gives the same bytes.** `crates/corpus` renders the reference mixes and compares them with
  `corpus/expected`. If they change and you didn't mean to change the sound, that is a bug. If you did, say so in the pull request, and
  why; `cargo run -p tapehand-corpus -- bless` writes the new ones, and the hashes have to come from Windows (MSVC).
- **Old projects keep working.** A new field in the project file is optional, and leaving it out renders as before.
- **Every change to a project can be undone** and is recorded in its history. Operations report what they did in numbers.
- **Errors say what to do,** and nothing is written when an operation fails. Exit codes are in [docs/commands.md](docs/commands.md).
- **`tapeh mcp` prints nothing but protocol to stdout.** Everything else goes to stderr.
- **Agents are kept in the project's folder, and wait for approval,** in `crates/mcp`. [SECURITY.md](SECURITY.md) lists what we promise; don't
  weaken it in passing.
- **Tests never call the real Claude.** They use `crates/cli/examples/tapeh-fake-claude.rs`. `tapeh eval` does call it, and costs money.
- **Only `crates/plugin-host` loads other people's code.**
- **Test signals are made in code.** Don't commit recordings.

## Style

- Comments say why, not what. Write plain English, for someone who doesn't know the code.
- When behavior changes, the README and the page in `docs/` that describes it change in the same pull request, and so does the spec if a
  decision did.
- After a release, or when docs and site look out of date, follow [the sync skill](.claude/skills/sync/SKILL.md). Its `check.py` compares them
  with the released program.
- Work on a branch and open a pull request against `main`.
