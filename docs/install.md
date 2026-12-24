# Installing tapehand

## With one line

macOS (Apple silicon) and Linux (x86-64):

```sh
curl -fsSL https://tapehand.sh/install.sh | sh
```

Windows (x86-64), in PowerShell:

```powershell
irm https://tapehand.sh/install.ps1 | iex
```

The two scripts are in [install/](../install). They fetch the archive for the system from the
[latest release](https://github.com/captured-ventures/tapehand/releases/latest), compare its checksum, copy its two programs into a
folder of the user and add that to the `PATH`. Run again, they update.

| | The programs | README and licences | The `PATH` |
|---|---|---|---|
| macOS, Linux | `~/.local/bin` | `~/.local/share/tapeh` | one line in your shell's own file, such as `~/.zshrc` or `~/.bashrc` |
| Windows | `%LOCALAPPDATA%\Programs\tapeh` | the same folder | your user's `PATH` |

**To remove tapehand,** delete `tapeh`, `tapeh-plugin-host`, the README and the licences from there, and take out what was added to the
`PATH`. Your projects stay as they are.

**To install one certain version,** set `TAPEH_INSTALL_FROM` to the address of its files first:
`https://github.com/captured-ventures/tapehand/releases/download/v<version>`. These are
[the versions there are](https://github.com/captured-ventures/tapehand/releases).

**Without the scripts,** unpack an archive from the release where you like, and add that folder to the `PATH`.

There is nothing else to install. `tapeh` is the program to use; `tapeh-plugin-host` is only needed for [plugins](plugins.md) and has to
stay next to it.

## What the programs need

The macOS programs need macOS 11 or later. The Linux `tapeh` is static, so it runs in any container; its `tapeh-plugin-host` needs glibc 2.34 or later (Ubuntu
22.04, Debian 12; not Alpine). The programs aren't signed by a known publisher: Windows may ask before the first start, and
macOS may block them if the archive came through a browser; `xattr -d com.apple.quarantine tapeh tapeh-plugin-host`
takes the mark off that it goes by.

## Building from source

This takes a current stable [Rust](https://rustup.rs) (on Windows also Visual Studio's C++ build tools,
which the Rust installer offers) and a few minutes:

```sh
cargo install --locked --git https://github.com/captured-ventures/tapehand tapehand-cli tapehand-plugin-host
```
