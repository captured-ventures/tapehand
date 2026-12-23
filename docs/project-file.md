# The project file

A project is one file, `*.tapeh.json` ([spec](specs/tapehand.md) §6.3), written pretty-printed with a stable key order. Any
unknown field is rejected. You can change it with an editor, but the [commands](commands.md) check each change and can undo it.
An example:

```json
{
  "version": 1,
  "sample_rate": 48000,
  "tracks": [
    { "id": "host", "file": "audio/host.wav", "role": "voice", "gain_db": -2.0, "pan": 0.0, "mute": false,
      "inserts": [ { "id": "voice_clean", "kind": "voice_clean" },
                   { "id": "bc", "kind": "broadcast", "params": { "drive": 4.0, "output": -8.0 } } ],
      "sends": [ { "bus": "room", "level_db": -16.0 } ] },
    { "id": "bed", "file": "audio/bed.wav", "role": "music", "gain_db": -8.0, "pan": 0.0, "mute": false,
      "duck_by": [ "host" ] }
  ],
  "buses": [ { "id": "room", "gain_db": 0.0, "return": true,
               "inserts": [ { "id": "reverb", "kind": "reverb", "params": { "decay": 0.8, "mix": 100.0 } } ] } ],
  "master": { "loudness": { "target_lufs": -16.0, "true_peak_dbtp": -1.0 }, "limiter": { "ceiling_dbtp": -1.0 },
              "tail_ms": 500.0, "ducker": { "depth": 10.0 } },
  "timeline": {
    "edits": [ { "op": "cut", "start": 34728000, "end": 34800000, "reason": "silence" } ],
    "automation": [ { "target": "ch/bed/main/gain", "at": 4320000, "value_db": -14.0, "glide_ms": 2000.0 } ],
    "crossfade_ms": 10.0
  },
  "history": [ { "op": "set", "args": { "target": "ch/bed/main/gain", "value": -8.0 },
                 "undo": [ { "path": "/tracks/1/gain_db", "before": 0.0 } ] } ]
}
```
