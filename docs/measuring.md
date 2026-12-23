# Loudness, analysis and detection

## A loudness target

With `master.loudness` set (`tapeh master --target-lufs -16`; the presets of [tapeh auto](auto.md) use
-16 for podcasts and -14 for music and video, all with -1 dBTP), `render` measures the mix's integrated loudness
(EBU R128, without the limiter), applies a static master gain (it also scales `mix/main/gain`
automation), runs the true-peak limiter at the ceiling (the lower of `true_peak_dbtp` and
`limiter.ceiling_dbtp`, within the limiter's -6..-1 dBTP) and measures again; if the limiter
moved it by more than 0.1 LU, one more render corrects the gain. The report's `loudness` gives
`measured_lufs`, `gain_db`, the `achieved_lufs` and `achieved_true_peak_dbtp` of the file as
written, and `pass` (±0.5 LU, true-peak ≤ the target). Bus renders and silent mixes are not
normalized (`applied: false`). `render --range <start>,<end>` (output time) writes a slice of the
full render: the same samples, the full program's gain.

## Measuring: analyze

`analyze` measures each track's edited source (pre-fader; `--post-insert` also after its
inserts), the rendered master and any `--file`: integrated LUFS, LRA, max momentary and
short-term, true-peak, sample peak, RMS, clipped samples, DC offset, L/R correlation, balance,
near-mono and a silent channel (set `--mono`), a noise floor, activity regions, crosstalk
between voice tracks, with `--ducking` how far the music is down while someone speaks, with
`--spectrum` the level per third octave, and with `--buses` each bus on its own. A mono file is measured as
played, on both channels (+3 LU over a one-channel reading).

## Finding: detect

`detect <kind>` finds `silence` (every selected track below -50 dBFS for
1.5 s; looks at the unmuted voice tracks, or at every unmuted track if there are none), `overlap` (two voices at once, beyond their
bleed), `clipping`, `level-jumps` and `loop` (music, see [Finding where to loop](video.md#finding-where-to-loop)); each
region has its output time in samples and seconds, its source time in samples, and a score (`loop` gives positions in the file).
For silence, `suggested_ops` holds `edit cut` steps (source time) that
trim each silence to 0.5 s: pass `{"ops": suggested_ops}` to `plan`, then apply them.

## Comparing: diff

`diff` compares two audio files (sample-exact or not, max and RMS difference, changed regions, LUFS and
true-peak deltas).

Methods and thresholds (a simple energy VAD with hysteresis, an envelope-
correlation bleed estimate) are documented in `crates/analysis`.
