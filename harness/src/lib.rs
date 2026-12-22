//! Opens converted packs with quickRS's own player code and checks their stems and times.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use qrs_audio::decode::{Pcm, decode};
use qrs_audio::stems::StemSet;
use qrs_formats::feedpak::StemInfo;
use qrs_formats::song_audio::{EncodedAudio, song_audio, song_stems};
use qrs_formats::{Keys, Package};
use serde::Deserialize;
use serde_json::Value;
use tabpak::convert::{Request, Source, Step, convert};
use tabpak::domain::Offset;
use tabpak::http::HttpError;
use tabpak::song::song_from;

#[derive(Debug, Deserialize, PartialEq)]
pub struct StemStats {
    pub rate: u32,
    pub channels: u16,
    pub frames: usize,
    pub first_impulse: Option<usize>,
    pub last_impulse: Option<usize>,
}

pub struct PackAudio {
    pub stems: BTreeMap<String, Pcm>,
    mix_stems: Vec<StemInfo>,
    mixdown: Option<String>,
}

impl PackAudio {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut package =
            Package::open(path, &Keys::default(), None).map_err(|error| error.to_string())?;
        let feedpak = package.feedpak().ok_or("expected a feedpak")?;
        let duration = feedpak
            .manifest
            .get("duration")
            .and_then(serde_json::Value::as_f64)
            .ok_or("missing numeric duration")?;
        let declared = feedpak.stems();
        let declared_count = feedpak
            .manifest
            .get("stems")
            .and_then(serde_json::Value::as_array)
            .ok_or("missing stem declarations")?
            .len();
        if declared.len() != declared_count || declared.is_empty() {
            return Err("invalid stem declarations".into());
        }

        let (mixer, full) = song_stems(&mut package)
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        let playable = song_audio(&mut package, false)
            .map_err(|error| error.to_string())?
            .ok_or("no playable stem")?;
        let mut stems = BTreeMap::new();
        for entry in &declared {
            let id = entry
                .get("id")
                .and_then(serde_json::Value::as_str)
                .ok_or("stem needs an id")?;
            let file = entry["file"].as_str().ok_or("stem needs a file")?;
            let audio = if mixer.is_empty() && declared.len() == 1 && playable.origin == file {
                Some(&playable)
            } else if id == "full" {
                full.as_ref().filter(|audio| audio.origin == file)
            } else {
                mixer
                    .iter()
                    .find(|stem| stem.info.id == id && stem.info.file == file)
                    .map(|stem| &stem.audio)
            }
            .ok_or_else(|| format!("{id}: player did not resolve {file}"))?;
            if stems
                .insert(id.to_owned(), decode_stem(id, audio)?)
                .is_some()
            {
                return Err(format!("{id}: duplicate stem id"));
            }
        }

        let longest = stems.values().map(Pcm::duration).fold(0.0, f64::max);
        if (duration - longest).abs() > 0.001 {
            return Err(format!(
                "duration {duration} s, longest decoded stem {longest} s"
            ));
        }
        let mixdown = if mixer.is_empty() || full.is_some() {
            let id = declared
                .iter()
                .find(|entry| entry["file"] == playable.origin)
                .and_then(|entry| entry["id"].as_str())
                .ok_or("playable stem was not declared")?;
            Some(id.to_owned())
        } else {
            None
        };
        Ok(Self {
            stems,
            mix_stems: mixer.into_iter().map(|stem| stem.info).collect(),
            mixdown,
        })
    }

    pub fn stats(&self) -> BTreeMap<String, StemStats> {
        self.stems
            .iter()
            .map(|(id, pcm)| (id.clone(), stats(pcm)))
            .collect()
    }

    pub fn check(&self, expected: &BTreeMap<String, StemStats>) -> Result<(), String> {
        let actual = self.stats();
        if actual.len() != expected.len() {
            return Err(format!(
                "expected stems {:?}, decoded {:?}",
                expected.keys(),
                actual.keys()
            ));
        }
        for (id, stats) in expected {
            let decoded = actual
                .get(id)
                .ok_or_else(|| format!("{id}: stem missing"))?;
            if decoded != stats {
                return Err(format!("{id}: expected {stats:?}, decoded {decoded:?}"));
            }
        }
        Ok(())
    }

    pub fn mix(self, rate: u32) -> StemSet {
        let mut stems = self.stems;
        let full = self.mixdown.and_then(|id| stems.remove(&id));
        let parts = self.mix_stems.into_iter().map(|info| {
            let pcm = stems.remove(&info.id).unwrap();
            (info, pcm)
        });
        StemSet::from_pcm(rate, parts.collect(), full).unwrap()
    }
}

fn decode_stem(id: &str, audio: &EncodedAudio) -> Result<Pcm, String> {
    let pcm = decode(audio).map_err(|error| format!("{id}: {error}"))?;
    if pcm.frames() == 0 {
        return Err(format!("{id}: no decoded frames"));
    }
    Ok(pcm)
}

fn stats(pcm: &Pcm) -> StemStats {
    let mut impulses = Vec::new();
    let mut peak = 0.0;
    for (frame, samples) in pcm
        .samples
        .chunks_exact(usize::from(pcm.channels))
        .enumerate()
    {
        let amplitude = samples
            .iter()
            .map(|sample| sample.abs())
            .fold(0.0, f32::max);
        if amplitude < 0.1 {
            continue;
        }
        // Keep the strongest sample in each impulse, ignoring nearby codec ringing.
        if impulses.last().is_none_or(|last| frame - last > 4096) {
            impulses.push(frame);
            peak = amplitude;
        } else if amplitude > peak {
            *impulses.last_mut().unwrap() = frame;
            peak = amplitude;
        }
    }
    StemStats {
        rate: pcm.rate,
        channels: pcm.channels,
        frames: pcm.frames(),
        first_impulse: impulses.first().copied(),
        last_impulse: impulses.last().copied(),
    }
}

/// Every timed event of a pack, by what it times.
pub type Times = BTreeMap<String, Vec<f64>>;

#[derive(Deserialize)]
struct Tab {
    meta: Value,
    tracks: Vec<Value>,
    videos: Vec<Value>,
}

/// The synthetic inputs the converter's own tests share.
pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures")
}

/// Convert `inputs/song.json` with the stems and cover in `inputs`, each fetched once, and the cover in the pack.
pub fn export(
    inputs: &Path,
    out: &Path,
    source: Source,
    offset: f64,
    stem_count: usize,
) -> PathBuf {
    export_with_report(inputs, out, source, offset, stem_count, &mut |_, _| {})
}

/// `export`, telling `report` how far it got.
pub fn export_with_report(
    inputs: &Path,
    out: &Path,
    source: Source,
    offset: f64,
    stem_count: usize,
    report: &mut dyn FnMut(Step, f32),
) -> PathBuf {
    let Tab {
        meta,
        tracks,
        videos,
    } = serde_json::from_slice(&fs::read(inputs.join("song.json")).unwrap()).unwrap();
    let song = song_from(&meta, tracks, videos).unwrap();
    let mut request = Request::new(song.parts_of(None), source, out.into());
    request.offset = Offset::from_seconds(offset).unwrap();
    let calls = Mutex::new(BTreeMap::new());
    let get = |url: &str| {
        *calls.lock().unwrap().entry(url.to_owned()).or_insert(0) += 1;
        if url == "https://i.ytimg.com/vi/fixture0001/hqdefault.jpg" {
            return Ok(include_bytes!("../../tests/fixtures/cover.jpg").to_vec());
        }
        let name = url
            .strip_prefix("https://audio4-1.songsterr.com/1/1/fixture/100/s/")
            .and_then(|file| file.strip_suffix(".opus"))
            .and_then(|track| track.parse::<usize>().ok())
            .filter(|&track| track < stem_count)
            .ok_or_else(|| HttpError::Failed(format!("unexpected fetch: {url}")))?;
        fs::read(inputs.join(format!("{name}.opus")))
            .map_err(|error| HttpError::Failed(error.to_string()))
    };
    let path = convert(&song, &request, &get, report).unwrap().path;
    let mut expected =
        BTreeMap::from([("https://i.ytimg.com/vi/fixture0001/hqdefault.jpg".into(), 1)]);
    for index in 0..stem_count {
        expected.insert(
            format!("https://audio4-1.songsterr.com/1/1/fixture/100/s/{index}.opus"),
            1,
        );
    }
    assert_eq!(calls.into_inner().unwrap(), expected);

    let mut package = Package::open(&path, &Keys::default(), None).unwrap();
    let cover = package.feedpak().unwrap().cover_bytes().unwrap();
    assert!(cover.starts_with(&[0xff, 0xd8]));
    path
}

/// Every timed event of a pack of the fixture song, checked against the fixture's own span.
pub fn chart_times(path: &Path, parts: usize, first: f64, offset: f64) -> Times {
    let mut package = Package::open(path, &Keys::default(), None).unwrap();
    assert_eq!(package.arrangements.len(), parts);
    let feedpak = package.feedpak().unwrap();
    let timeline_path = feedpak.manifest["song_timeline"]
        .as_str()
        .unwrap()
        .to_owned();
    let timeline = feedpak.read_json(&timeline_path).unwrap();
    let mut all = Times::new();
    let origin = first + offset;
    for (name, count, last) in [
        ("beats", 5, 1.667),
        ("sections", 2, 1.0),
        ("tempos", 2, 1.0),
        ("time_signatures", 2, 1.0),
    ] {
        let times: Vec<_> = timeline[name]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["time"].as_f64().unwrap())
            .collect();
        // The first tempo and signature declare the state at audio time zero.
        let initial_state = matches!(name, "tempos" | "time_signatures");
        span(
            &times,
            count,
            if initial_state { 0.0 } else { origin },
            origin + last,
        );
        all.insert(name.into(), times[usize::from(initial_state)..].to_vec());
    }
    for info in package.arrangements.clone() {
        let arr = package.load_info(&info, 1.0).unwrap();
        let notes: Vec<_> = arr.notes.iter().map(|note| note.time).collect();
        let chords: Vec<_> = arr.chords.iter().map(|chord| chord.time).collect();
        let chord_notes = arr
            .chords
            .iter()
            .flat_map(|chord| chord.notes.iter().map(|note| note.time))
            .collect();
        let shapes = arr
            .handshapes
            .iter()
            .flat_map(|shape| [shape.start, shape.end])
            .collect();
        let anchors: Vec<_> = arr.anchors.iter().map(|anchor| anchor.start).collect();
        span(
            &notes,
            if info.is_bass { 5 } else { 3 },
            origin,
            origin + 1.667,
        );
        if info.is_bass {
            assert!(chords.is_empty());
        } else {
            span(&chords, 2, origin + 0.5, origin + 1.333);
        }
        // The first anchor declares the initial fret window at audio time zero.
        span(&anchors, 2, 0.0, origin + 1.0);
        let beats: Vec<_> = arr.beats.iter().map(|beat| beat.time).collect();
        let sections: Vec<_> = arr.sections.iter().map(|section| section.start).collect();
        assert_eq!(beats, all["beats"]);
        assert_eq!(sections, all["sections"]);
        for (kind, times) in [
            ("notes", notes),
            ("chords", chords),
            ("chord notes", chord_notes),
            ("handshapes", shapes),
            ("anchor changes", anchors[1..].to_vec()),
        ] {
            all.insert(format!("{}/{kind}", info.key), times);
        }
    }
    all
}

/// `count` times running from `first` to `last`.
pub fn span(times: &[f64], count: usize, first: f64, last: f64) {
    assert_eq!(times.len(), count, "{times:?}");
    exact_time(times[0], first);
    exact_time(times[count - 1], last);
}

/// `actual` is `expected` up to float noise.
pub fn exact_time(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "time {actual}, expected {expected}"
    );
}

/// quickRS's mixer plays every impulse, and muting the lead silences only the lead's.
pub fn check_mix(audio: PackAudio, impulses: &[usize]) {
    let rate = audio.stems["full"].rate;
    let mix = audio.mix(rate);
    let mut controls = mix.default_mix();
    let default = mix.mix(&controls);
    assert_eq!(default.frames(), mix.frames);
    assert!(mix.frames > 0);
    assert!(Arc::ptr_eq(&default.samples, mix.full.as_ref().unwrap()));
    for &frame in impulses {
        assert!(
            peak(&default.samples, frame) > 8_000,
            "default mix at frame {frame}"
        );
    }
    if let Some(lead) = mix.stems.iter().position(|stem| stem.info.id == "lead") {
        assert!(controls.iter().all(|stem| stem.on));
        controls[lead].on = false;
        let muted = mix.mix(&controls);
        assert!(
            peak(&muted.samples, impulses[0]) < 2_500,
            "lead still audible"
        );
        for &frame in &impulses[1..] {
            assert!(
                peak(&muted.samples, frame) > 8_000,
                "muted another stem at frame {frame}"
            );
        }
    }
}

fn peak(stereo: &[i16], frame: usize) -> u16 {
    stereo[2 * (frame - 128)..2 * (frame + 129)]
        .iter()
        .map(|x| x.unsigned_abs())
        .max()
        .unwrap()
}
