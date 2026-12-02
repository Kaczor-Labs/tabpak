# Pack harness

Run from the checkout root:

```sh
cargo nextest run --manifest-path harness/Cargo.toml
```

The harness opens the generated packs with the quickRS version pinned by the
desktop app. It draws no windows, opens no audio devices, and fetches stems and
covers from fixtures. Normal tests require no network once Cargo has the dependencies.

`baseline.json` records frames and impulse positions decoded by that player.
Frame indices start at zero. The positional checks use the strongest sample in
each impulse, so nearby codec ringing does not count as another impulse. The
offset check also compares decoded samples bit for bit. The converter emits
its initial tempo, time signature and fret window at audio time zero. The
harness checks that zero separately and checks the signed shift for timed changes.

The checked-in inputs are synthetic. To regenerate them, run
`python3 harness/fixtures/generate.py` with FFmpeg (libopus and libmp3lame) and
`oggenc` on your PATH. Codec versions can change the encoded bytes and decoded
samples. Compare the results before updating the fixtures or baseline.

To run the separate 90-second job with eight input stems and eight exported stems:

```sh
cargo test --manifest-path harness/Cargo.toml --test exported long_eight_stem_pack -- --ignored --exact
```

This job uses Python and FFmpeg to generate inputs in a temporary directory.
