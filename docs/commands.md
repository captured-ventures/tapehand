# Commands

Every command that reads or changes a project is an operation from `crates/ops` ([spec](specs/tapehand.md) §6.4); `mcp`, `auto`,
`eval`, `requests`, `approve`, `reject` and `op` are built on them. **`tapeh <command> --help` lists every flag;** this page has the
ones you need most.

`--json` prints a JSON report, `--dry-run` applies the change in memory and writes nothing, and every change is recorded so
`tapeh undo` can revert it. Two things can't be reverted: an undo, and `init --force`, which starts the project over, history
included. Paths inside a project are relative to the project file's directory.

## What a render may replace

A render replaces the output file if it exists, but never a file the project needs: the project file, audio its tracks and
clips play, a plugin's preset, or anything in `.tapeh/`, where tapehand keeps its own files. Nor does it replace another project
(`*.tapeh.json`). Undo couldn't bring those back, so such an output is refused (exit 2) before anything is mixed, on a dry run
too. Audio that only another project plays can be replaced: it may be a render of this one.

## Examples

```sh
tapeh init show.tapeh.json
tapeh add-track show.tapeh.json audio/host.wav  --role voice          # id "host" from the file name
tapeh add-track show.tapeh.json audio/guest.wav --role voice --mono left
tapeh add-track show.tapeh.json ~/music/bed.wav --role music --id bed --copy   # outside: copy into audio/
tapeh set show.tapeh.json ch/bed/main/gain -8                         # static value
tapeh set show.tapeh.json ch/bed/main/gain -14 --at 1:30 --glide 2000 # automation (output time)
tapeh insert show.tapeh.json add host voice-clean
tapeh insert show.tapeh.json add host broadcast --id bc --param drive=4 --param output=-8
tapeh duck show.tapeh.json bed --by host,guest --param depth=10       # duck the bed under the voices
tapeh clip show.tapeh.json add bed --loop --loop-length 1:30          # loop the bed (see video.md)
tapeh edit show.tapeh.json cut 12:03.500 12:05 --reason silence       # source time
tapeh edit show.tapeh.json uncut 12:04 12:05                          # restore part of a cut
tapeh master show.tapeh.json --ceiling-dbtp -1 --target-lufs -16 --tail-ms 500
tapeh analyze show.tapeh.json                                         # loudness, peaks, noise floor, activity, crosstalk
tapeh detect show.tapeh.json silence --json                           # regions + suggested edit cuts
tapeh detect show.tapeh.json overlap                                  # also: clipping, level-jumps
tapeh detect show.tapeh.json loop                                     # tempo, bars and loop points of the music
tapeh render show.tapeh.json -o out/preview.wav --range 10:00,10:30   # a preview slice (output time)
tapeh diff show.tapeh.json out/a.wav out/b.wav                        # compare two renders
tapeh info show.tapeh.json --json
tapeh history show.tapeh.json
tapeh undo show.tapeh.json
tapeh requests show.tapeh.json                                        # what an agent asked for that waits for you (see mcp.md)
tapeh approve show.tapeh.json p1                                      # run it; or: tapeh reject show.tapeh.json p1
tapeh plan show.tapeh.json '[{"op": "edit", "args": {"action": "keep_only", "start": "0:10", "end": "58:00"}}]' --json   # try steps, write nothing
tapeh plan show.tapeh.json cuts.json --json                           # the same from a file, or - for stdin
tapeh render show.tapeh.json -o out/show.wav --format pcm24 --json    # f32 if not given; also pcm16
tapeh schema set                                                     # JSON Schemas of an op's args and report
tapeh op set show.tapeh.json --args '{"target": "mix/main/gain", "value": -1}'   # any op, raw JSON args
tapeh op set show.tapeh.json --args gain.json                         # the same from a file, or - for stdin
```

## JSON in quotes, and PowerShell

The examples here are for Bash and similar shells (macOS, Linux, Git Bash). **JSON in quotes needs one of those:** Windows
PowerShell and cmd change the quotes. There, give `plan` and `op --args` a file (its path is relative to the project
directory), or in PowerShell pipe the JSON in. Use a file if it has letters like `é`: Windows PowerShell pipes them as `?`.

```powershell
'{"target": "mix/main/gain", "value": -1}' | tapeh op set show.tapeh.json --args -
'[{"op": "edit", "args": {"action": "keep_only", "start": "0:10", "end": "58:00"}}]' | tapeh plan show.tapeh.json - --json
'{"target": "mix/main/gain", "value": -1}' > gain.json; tapeh op set show.tapeh.json --args gain.json
```

## The other operations

`remove-track`, `track` (several track settings at once), `bus add|set|remove`,
`send <track> <bus> --level-db --tap input|pre|post`, `insert remove|set-param|bypass`,
`clip set|remove|clear`, `edit keep-only`, `plugins`. For effects and buses see [Effects](effects.md), for plugins
[Plugins](plugins.md).

## Targets of `set`

`ch/<track>/main/gain|pan|mute` and `mix/main/gain|mute` (these can be automated
with `--at`), and statically `ch/<track>/role|mono`, `ch/<track>/fx/<insert>/p/<param>`,
`ch/<track>/fx/<insert>/bypass`, `ch/<track>/send/<bus>/level`, `bus/<bus>/gain|mute`,
`bus/<bus>/fx/<insert>/p/<param>` and `.../bypass`, `ducker/<param>`.

## Times

Times are integer samples at 48 kHz or strings: clock time `"hh:mm:ss.fff"` / `"mm:ss.fff"`, or a
unit, `"12.5s"` / `"250ms"`, or a video frame at its rate, `"120f@29.97"` / `"120f@30000/1001"`
(23.976, 29.97, 59.94 and 119.88 mean the exact NTSC ratios; each frame is rounded to a sample on
its own, so nothing drifts). A decimal without a unit (`1.5`) is rejected as ambiguous. Cuts are
in source time (the files' own timeline) and apply to every track before any processing, with an
equal-power crossfade at each join; automation `at` is in output time (the edited render). Track
files are WAV, FLAC, MP3 or AAC, see [Audio files](audio-files.md).

## Exit codes

0 ok, 2 invalid arguments, 3 validation failure (the arguments don't fit the
project, or the result would break a project rule; nothing is written), 4 I/O (for `auto` and
`eval` also: `claude` not found), 5 `tapeh auto` ran but the project fails a goal check (and
`tapeh eval --min-pass-rate` not met). With `--json` a failure prints
`{"error": {"code", "kind", "message"}}`. A render that misses its loudness target exits with 0: see
`loudness.pass` in its [report](measuring.md#a-loudness-target).
