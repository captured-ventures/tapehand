# Contributing

Bug reports, ideas and pull requests are welcome.

## Reporting a bug

Open an issue with what you ran, what happened and what you expected, plus `tapeh --version` and your system. The project file
(`*.tapeh.json`) helps a lot, and so does the output with `--json`. We rarely need your audio: `tapeh analyze` on it says most
of what matters. For security problems see [SECURITY.md](SECURITY.md).

## Changing something

For anything bigger than a fix, open an issue first, so that you don't build something we can't take.

You need a current stable [Rust](https://rustup.rs), on Windows with Visual Studio's C++ build tools:

```sh
cargo test --workspace --locked
```

The tests need no audio device, no installed plugins and no Claude account. How the code is laid out, and the rules a change has to
follow, are in [AGENTS.md](AGENTS.md). They are the same for people and agents.

In the pull request, say what changes for someone who uses tapehand, and how you checked it. One topic per pull request. A
maintainer has to approve the first CI run, which tests on Windows, Linux and macOS.

## License

tapehand is under the [MIT license](LICENSE). By contributing you agree that your contribution is too, and that you have the
right to give it. Please don't add code, audio or presets under other terms; if a new dependency is needed, its license has to be in
`about.toml`.
