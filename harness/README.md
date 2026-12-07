# Pack harness

Run from the checkout root:

```sh
cargo nextest run -p tabpak-harness
```

The harness opens the generated packs with quickRS's own player code, pinned
once for the whole workspace in the root `Cargo.toml`. It draws no windows, opens
no audio devices, and fetches stems and covers from `tests/fixtures`. Normal tests
require no network once Cargo has the dependencies. They need `ffmpeg` on the PATH
and, on Linux, ALSA's development files (`libasound2-dev` on Debian and Ubuntu),
which quickRS's audio crate builds against.

`baseline.json` records frames and impulse positions decoded by that player.
Frame indices start at zero. The positional checks use the strongest sample in
each impulse, so nearby codec ringing does not count as another impulse. The
offset check also compares decoded samples bit for bit. The converter emits
its initial tempo, time signature and fret window at audio time zero. The
harness checks that zero separately and checks the signed shift for timed changes.

The checked-in inputs are synthetic. To regenerate them, run
`python3 tests/fixtures/generate.py` with FFmpeg (libopus and libmp3lame) and
`oggenc` on your PATH. Codec versions can change the encoded bytes and decoded
samples. Compare the results before updating the fixtures or baseline.

To run the separate 90-second job with eight input stems and eight exported stems:

```sh
cargo run --release -p tabpak-harness --example long_eight_stem_pack
```

This job uses Python and FFmpeg to generate inputs in a temporary directory.
