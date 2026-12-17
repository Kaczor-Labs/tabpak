# Tabpak

Tabpak turns a [Songsterr](https://www.songsterr.com) tab into a song you can play in [quickRS](https://github.com/arpan2711/quickRS-player). Paste a link or type a song's name, switch on your parts, press Convert. It is for guitar and bass players who use quickRS and want a song that has a tab on Songsterr but no chart yet.

![A converted song: the sound, the parts and the result](docs/song.png)

## What you get

- **Every guitar and bass part** of the tab, with its tuning, capo, bends, slides, hammer-ons, palm mutes, harmonics and chords, as a [feedpak](https://github.com/got-feedback/feedpak-spec) file.
- **Three kinds of sound**, your pick per song:
  - **Recording**: the real recording, from the YouTube video Songsterr synced to the tab measure by measure. Notes land where the band plays them. A private or removed video is skipped and the next synced one is used.
  - **Songsterr sound**: Songsterr's own playback. Each part you pick gets its own track, next to "Rest of the band" and a full mix, so quickRS's mixer can mute your part while you play it. The notes follow the tab's own tempo the way Songsterr's player does: tempo changes, swing, fermatas, grace notes, pickup measures and repeats. After each conversion Tabpak checks every part's notes against its sound and tells you when they are out of step.
  - **My file**: your own audio file, with the notes placed by Songsterr's sync for the song's video. A field shifts the notes when your file starts earlier or later.
- **A look at each part before you convert**: tuning, note count, and a strip that shows where in the song the part plays.
- **Your songs in one list**, with a key that opens quickRS.

| Search by name | A song with many parts |
| --- | --- |
| ![Search results from Songsterr](docs/search.png) | ![Seven parts, all switched on](docs/parts.png) |

Tabpak wears quickRS's own look: it draws with quickRS's `qrs-ui` crate and follows the theme you set in quickRS.

## Status

In use on macOS. On Linux the tests pass and the terminal commands convert songs; the window is not tried there. Windows: not tried.

## Install and run

You need:

- Rust 1.98 or newer ([rustup.rs](https://rustup.rs)).
- [quickRS](https://github.com/arpan2711/quickRS-player), to play the songs.
- [yt-dlp](https://github.com/yt-dlp/yt-dlp) on your `PATH`, only for the Recording sound (`brew install yt-dlp`). Songsterr sound and My file work without it.
- [ffmpeg](https://ffmpeg.org) on your `PATH`, only for an audio file Tabpak's own decoders cannot read (`brew install ffmpeg`).

Run the window from a checkout:

```sh
cargo run --release -p tabpak-desktop
```

On a Mac, build the app and put it in Applications:

```sh
./scripts/bundle-mac.sh /Applications
```

Songs go to `~/quickRS-songs`. If quickRS does not look there yet, the sidebar shows a key that adds the folder to quickRS's song folders.

## Use

In the window:

1. Paste a Songsterr link (`Ctrl V`, `⌘V` on a Mac), or type a song or artist and pick it from the list. A link to a bass tab switches on the bass part; a link to a guitar tab, the guitar parts.
2. Pick the sound and switch your parts on or off.
3. Press Convert (`Ctrl Enter`). The song lands in your songs folder; "Play in quickRS" opens quickRS.

From a terminal, `tabpak` does the same without the window (`cargo build --release` puts it in `target/release`):

```sh
tabpak search master of puppets
tabpak info https://www.songsterr.com/a/wsa/metallica-master-of-puppets-tab-s455118
tabpak convert https://www.songsterr.com/a/wsa/metallica-master-of-puppets-tab-s455118 --only bass --audio songsterr
```

`tabpak info` and `tabpak convert` also take the song's number, the first column `tabpak search` prints, in place of a link.

To convert a local score without the network, run `tabpak convert <score.json> --audio <file>`.

Songsterr's stems download and mix on up to four workers. Set `TABPAK_STEM_WORKERS=1` to use one.

`tabpak convert` takes:

| Flag | Meaning |
| --- | --- |
| `--only bass\|guitar\|all` | Convert these parts. The last `--only` wins. Without it: the bass parts for a link to a bass tab, else all. A tab with no part of the kind asked for converts all its parts. |
| `--audio recording\|songsterr\|<file>` | Where the sound comes from; any other value is the path of your own audio file. Without it: `recording`. |
| `--video <YouTube id>` | Take the recording and its sync from this video. `--video` and `--audio` both pick the sound: the later one wins. |
| `--out <folder>` | Where the file goes. Without it: `~/quickRS-songs`. |
| `--offset <seconds>` | Move every note by a finite number of seconds. Negative values move notes earlier. |

## Map of the repo

| Path | What it holds |
| --- | --- |
| `src/songsterr.rs` | Songsterr's pages and files: search, a song's parts, tab data, synced videos. |
| `src/score.rs` | Reads and checks local score files. |
| `src/song.rs` | A song to convert: its parts, timing and videos, where its tab comes from, and the stems a pack of Songsterr's sound gets. |
| `src/domain.rs` | What tabpak knows about a song with no I/O: instruments and tunings, and checked inputs such as video IDs and offsets. |
| `src/chart/` | Tab to chart: repeats unrolled, notes and techniques, note times from the tab's tempo as Songsterr's player counts them, measure times from the sync points. |
| `src/audio.rs`, `src/audio/` | Sound in and out: yt-dlp download, decoding (AAC, Opus, MP3, FLAC, WAV, Ogg), Ogg Vorbis encoding, and Songsterr's stems mixed on a few worker threads. |
| `src/cover.rs` | The cover: a synced video's thumbnail, cut to a square. |
| `src/feedpak.rs` | The feedpak file: manifest, zip, and reading back the songs already made. |
| `src/convert.rs` | One conversion from start to end, and the check of notes against Songsterr's sound. |
| `src/http.rs`, `src/error.rs` | Fetching over HTTPS, and errors that say what failed and what to do next. |
| `src/host.rs` | The computer: folders, helper programs, and how many threads Songsterr's stems take. |
| `src/cli.rs`, `src/main.rs` | The terminal commands and the `tabpak` program that runs them. |
| `desktop/` | The window, as the package `tabpak-desktop`, so `tabpak` builds without it. |
| `desktop/src/quickrs.rs`, `desktop/src/open.rs` | quickRS on this computer: its settings, song folders and theme, and starting it; opening files and folders in the file browser. |
| `desktop/src/ui/` | The window: its state in `mod.rs`, drawing in `stage.rs` and `sidebar.rs` with the pieces they share in `drawing.rs`, background work in `worker.rs`, settings in `prefs.rs`. |
| `desktop/examples/shots.rs` | Draws every state of the window to PNG files without opening a window. |
| `desktop/tests/window.rs` | Draws the window's offline states headless. |
| `harness/` | Opens converted packs with quickRS's own player code and checks their stems and times; see `harness/README.md`. |
| `tests/fixtures/` | The made-up tab, stems, cover and audio files the tests share, and `generate.py`, which makes them. |
| `tests/offline.rs` | Runs the terminal commands and local score conversions without the network. |
| `tests/deps.rs` | Holds `tabpak` free of the crates only the window needs. |
| `tests/golden.rs`, `tests/golden/timing.jsonl` | Made-up tabs with the times Songsterr's player gives them, and the test that holds the converter to them. |
| `AGENTS.md` | Rules for people and coding agents who change the code. |
| `.github/workflows/ci.yml` | The checks every pull request runs: format, Clippy, the tests and a secret scan. |
| `scripts/bundle-mac.sh` | Builds `Tabpak.app`. |
| `assets/icon.png` | The app icon. |
| `docs/` | The pictures in this README. |

## Develop and test

```sh
cargo nextest run --workspace   # every test: the converter's, the headless window's and the pack harness's; settings in .config/nextest.toml
cargo nextest run               # only the converter's tests
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p tabpak-desktop --example shots -- shots ~/quickRS-songs   # every window state as a PNG in shots/ (needs the network)
```

The test commands need [cargo-nextest](https://nexte.st) (`cargo install cargo-nextest --locked`). The pack harness needs `ffmpeg` on the PATH and, on Linux, ALSA's development files (`libasound2-dev` on Debian and Ubuntu), which quickRS's audio crate builds against.

To check converted songs with quickRS's own checker on a Mac:

```sh
/Applications/quickRS.app/Contents/MacOS/quickrs-cli verify-library ~/quickRS-songs --audio --no-twins
```

The window is egui, drawn with quickRS's `qrs-ui`; folders, safe file writes and graphics start-up come from [fastframe](https://github.com/crmne/fastframe).

## Fair use

Tabpak is not affiliated with Songsterr, YouTube or quickRS. It reads what Songsterr's own web player reads. Tabs belong to the people who wrote them and recordings to their owners: convert for your own practice, and do not share the files.

## Links

- [quickRS](https://github.com/arpan2711/quickRS-player), the player and the `qrs-ui` look (MIT, © arpan2711).
- [feedpak spec](https://github.com/got-feedback/feedpak-spec), the song format.
- [fastframe](https://github.com/crmne/fastframe), desktop plumbing for egui apps (MIT).
- [symphonia](https://github.com/pdeljanov/Symphonia) and [symphonia-opus](https://crates.io/crates/symphonia-opus), audio decoding (MPL-2.0).

## License

MIT, see [LICENSE](LICENSE).
