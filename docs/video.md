# Audio for video: clips, loops and an exact length

A track without clips plays its whole file from the start. `clip` places parts of files on a track
instead: where each starts, which part of the file plays, its gain and fades, and a loop. With a
program length (`master --length`) the render is exactly that long, to the sample, and a loop with no
length of its own runs to its end.

```sh
tapeh init spot.tapeh.json
tapeh master spot.tapeh.json --length 540f@29.97 --target-lufs -14           # the picture's length
tapeh add-track spot.tapeh.json audio/line1.wav --role voice --id vo --start 45f@29.97
tapeh clip spot.tapeh.json add vo --file audio/line2.wav --start 210f@29.97  # more lines, same track
tapeh add-track spot.tapeh.json audio/bed.wav --role music
tapeh detect spot.tapeh.json loop                                            # where the bed can loop
tapeh clip spot.tapeh.json add bed --loop --loop-start 0 --loop-end 9.6s --fade-out-ms 1500
tapeh insert spot.tapeh.json add vo broadcast                                # the channel strip
tapeh duck spot.tapeh.json bed --by vo --param depth=12                      # mid-side ducking
tapeh analyze spot.tapeh.json --ducking                                      # how far the bed is really down
tapeh render spot.tapeh.json -o out/spot.wav
```

- **Loops** repeat exactly every `end − start` samples, so a loop cut on the bar stays on the beat.
  Each seam is crossfaded (`--loop-crossfade-ms`, default 10) with the audio just before and after the
  region, at equal power corrected for how alike the two sides are, so matching material gets no level
  bump. A loop over a whole file has no audio around it: its seams are hard, and the report says so.
- <a id="finding-where-to-loop"></a>**Finding where to loop:** `detect loop` measures the tempo and the bars of the music tracks' files
  (or of `--files`) and lists stretches of whole bars that can repeat, best first, as positions in the
  file; with `--json`, `suggested_ops` has the `clip` step for the best one. What comes before the loop
  plays once, as an intro. It needs a steady beat and says so when it finds none (pads, ambience).
  The tempo may come out as half of what you would call it: a bar is then two of yours, and the loops
  hold. If it comes out as twice, take an even number of bars. A faint beat (`confidence` below 0.25)
  or another tempo that fits nearly as well (`other_bpm`) gets a note: listen first, or settle it with
  `--bpm` and `--beats-per-bar`.
- **Clip positions** are on the timeline before cuts, the one `edit` uses. Cuts move everything after
  them, which breaks sync with a picture: when the program length is fixed, the report of `edit --json`
  has a note about it.
- **Ducking is mid-side**: the ducker lowers the middle of the music between 150 Hz and 5 kHz, where
  the voice sits, and leaves the sides, the lows and the air alone, so the music keeps its size.
  `analyze --ducking` measures it from renders, over the parts where someone speaks: `voice_band_db`
  is the mid between 300 Hz and 3 kHz, `attenuation_db` the whole signal. On wide music the second is
  small however well the voice is cleared.
