# Plugins

An insert can be any VST3 or CLAP effect installed on the computer, on Windows, Linux and macOS.

```sh
tapeh plugins                                                              # what is installed (--search reverb)
tapeh plugins "Dragonfly Hall Reverb"                                      # its parameters, and how they read
tapeh insert song.tapeh.json add vox vst3 --plugin "Compressor Stereo" --param "Ratio=3:1" --param "Attack time=10 ms"
tapeh bus song.tapeh.json add hall --return
tapeh insert song.tapeh.json add hall vst3 --bus --plugin "Dragonfly Hall Reverb" --id verb --param "Dry Level=0 %" --param "Decay=2.5 s"
tapeh send song.tapeh.json vox hall --level-db -12
tapeh set song.tapeh.json "bus/hall/fx/verb/p/Low Cut" "120 Hz"
tapeh insert song.tapeh.json add drums vst3 --plugin "CHOWTapeModel" --preset presets/warm.vstpreset
tapeh insert song.tapeh.json add bass clap --plugin "Compressor Stereo"     # the CLAP version of a plugin
```

- **The kind is the format,** `vst3` or `clap`, and `tapeh plugins` shows it. Many plugins come as both and sound the
  same in either; `tapeh plugins <name>` shows the VST3 one unless `--kind clap` is given.
- **Values** are texts, as the plugin shows them (`"2.5 s"`, `"-6 dB"`, `"Tank"`), or a number from 0 to 1, the
  position of the knob. Quote a value that has no units, or it is taken for a position: `--param "Ratio='3'"`.
  The report says how each value reads afterwards. One the plugin doesn't have is refused, with its scale.
- **Presets** are `.vstpreset` files inside the project's directory. Values set on top of one win. CLAP has no
  common preset file: a CLAP plugin can only be given one it reads itself, and many read none. Use its VST3
  version there.
- **On a return, turn the plugin's dry sound off:** the tracks are in the main mix already.
- **Look-ahead is compensated** on tracks. On a bus a plugin that delays the sound is refused. A render
  notes when a reverb's tail is cut off; many reverbs don't say how long they ring, so that is a guess.
- **A plugin runs in its own process.** One that crashes, hangs (60 s without an answer) or puts out invalid
  samples ends the render with an error that names it, and no file is written.
- **Repeatable is up to the plugin.** tapeh's own effects give the same samples every time on one system (between
  Windows, Linux and macOS the last digits can differ). Many plugins do too on one computer, but not all, and renders that used one say so. The project records the plugin's
  version, and a render notes when another one is installed.
- **On another computer,** whatever its system, the plugin has to be installed too. A bypassed insert isn't loaded, so `tapeh insert ...
  bypass` renders the project without it.
- **What doesn't work:** instruments, side-chain inputs and further outputs, automating a plugin's parameters, its
  own window, 32-bit plugins, plugins for Intel Macs only, and formats other than VST3 and CLAP (so no AU). Licences are the plugin's business: activate
  it in its own program or a DAW first.

Plugins are looked for in the system's VST3 and CLAP folders and those in `TAPEH_PLUGIN_PATH` and `CLAP_PATH`.
`TAPEH_PLUGIN_HOST` names the helper if it isn't next to `tapeh`, `TAPEH_PLUGIN_TIMEOUT` the seconds a plugin may
take. In a Linux container many plugins need X11 libraries though no window is opened; the error says which is
missing.

A plugin is somebody else's native code, with your user's rights. `tapeh mcp` and `tapeh auto` therefore run none
unless they are started with `--plugins`.

VST is a trademark of Steinberg Media Technologies GmbH.
