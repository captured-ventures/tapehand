# Effects and effect returns

| `insert ... add <track>` | What it does | Parameters |
|---|---|---|
| `eq` | low and high cut, two shelves, three bells; flat until set | `low_cut`, `low_freq`, `low_gain`, `bell1_freq`, `bell1_gain`, `bell1_q` (also `bell2`, `bell3`), `high_freq`, `high_gain`, `high_cut`, `output` |
| `compressor` | one gain for both channels, soft knee, dry / wet mix | `threshold`, `ratio`, `knee`, `attack`, `release`, `makeup`, `sc_low_cut`, `mix` |
| `reverb` | a room, hall or church; `decay` is the time to fall by 60 dB | `decay`, `size`, `predelay`, `damp`, `low_cut`, `high_cut`, `width`, `mix` |
| `delay` | repeating echoes, side to side with `ping_pong` | `time`, `feedback`, `ping_pong`, `low_cut`, `high_cut`, `mix` |
| `broadcast` | a voice channel strip: compressor, de-esser, detail, expander | `tapeh insert ... --json` reports them all, with their ranges |
| `voice-clean` | neural noise removal (delays the sound; compensated) | the same |

They run in chain order before the fader. Only `voice-clean` adds latency. A **bus** is the sum of what
tracks send to it, through its own inserts and fader. With `--return` it is an **effect return**: it
is added to the main mix, so several tracks can share one reverb, each by as much as its send says.

```sh
tapeh analyze song.tapeh.json --spectrum                                    # third octaves: what sticks out
tapeh insert song.tapeh.json add vox eq --param low_cut=90 --param bell1_freq=400 --param bell1_gain=-5
tapeh insert song.tapeh.json add vox compressor --param threshold=-26 --param ratio=3 --param makeup=4
tapeh analyze song.tapeh.json --post-insert                                 # and what the compressor takes off
tapeh bus song.tapeh.json add room --return
tapeh insert song.tapeh.json add room reverb --bus --param decay=0.9 --param size=9
tapeh send song.tapeh.json vox room --level-db -12
tapeh send song.tapeh.json drums room --level-db -18
tapeh analyze song.tapeh.json --buses                                       # how wet that is, in LU
```

- **On a return, `mix` is 100:** the tracks are in the main mix already. `insert add` sets it when a
  reverb or delay is added to a return bus, and `render` says so when it isn't.
- **A return is ducked like the tracks that feed it:** what a ducked bed sends is ducked there too,
  what the voices send isn't. Returns come before the master fader, limiter and loudness target.
- **Without `--return`** a bus is a separate mix (a mix-minus, a stem): not in the main render,
  `tapeh render --bus <id>` renders it. A return can be rendered on its own in the same way.
- **Reverb and echoes ring on.** The render ends where the longest track does, unless `master
  --tail-ms` or `--length` gives them time; `render` notes how much is cut off.
- `voice-clean` can't go on a bus: its delay is compensated on tracks only. At most 7 buses. Sends,
  buses and effect parameters can't be automated yet, and the master takes no inserts.
