# Audio files

| Content | Files |
|---|---|
| WAV: PCM 16, PCM 24 or float 32 | `.wav` |
| FLAC: the same samples as the WAV it was made from | `.flac` |
| MP3 | `.mp3` |
| AAC-LC | `.m4a`, `.aac`, and the first audio track of an `.mp4` or `.mov` video |

Mono or stereo, 8-384 kHz; the content decides, not the name. Not read: HE-AAC (`tapeh` says so
instead of decoding half of its spectrum), ALAC, Ogg, Opus, AIFF, more than two channels. Convert those first:
`ffmpeg -i in.webm -ac 2 out.wav`. Renders are WAV.

MP3 and AAC encoders put silence in front of the sound, 20 to 50 ms of it. Where the file states how
much (nearly every MP3 made by LAME, MP4s with an edit list, iTunes files) it is taken off to the sample,
at both ends; the audio of a video starts where it does in the video. Where the file doesn't, `tapeh`
leaves it in, as ffmpeg does, and the report has a note: `tapeh clip ... --from` can skip it. Damaged
parts become silence of the same length, with a note, so the rest stays in sync. If more than a tenth
of the file can't be decoded, it is refused. An MP3, FLAC or `.aac` file that ends early is used as far as it
goes, with a note where that can be told; a WAV file that ends early is refused.
