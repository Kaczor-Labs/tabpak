use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use qrs_audio::decode::{Pcm, decode};
use qrs_formats::song_audio::{Codec, EncodedAudio};
use qrs_formats::{Keys, Package};
use serde::Deserialize;
use serde_json::Value;
use tabpak::convert::{Request, Source, Step, convert_with, song_from};
use tabpak_harness::{PackAudio, StemStats};
use toml_edit::DocumentMut;

const RATE: u32 = 48_000;
const IMPORTS: [&str; 5] = ["wav", "flac", "ogg", "mp3", "m4a"];
const SHORT_IMPULSES: [usize; 3] = [24_000, 48_000, 72_000];

type Times = BTreeMap<String, Vec<f64>>;

#[derive(Deserialize)]
struct Baseline {
    stems: BTreeMap<String, BTreeMap<String, StemStats>>,
    repeated_encode_samples_equal: bool,
}

#[derive(Deserialize)]
struct Tab {
    meta: Value,
    tracks: Vec<Value>,
    videos: Vec<Value>,
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

fn export(inputs: &Path, out: &Path, source: Source, offset: f64, stem_count: usize) -> PathBuf {
    export_with_report(inputs, out, source, offset, stem_count, &mut |_, _| {})
}

fn export_with_report(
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
    let request = Request {
        parts: song.parts_of(None),
        source,
        out_dir: out.into(),
        offset,
    };
    let calls = Mutex::new(BTreeMap::new());
    let get = |url: &str| {
        *calls.lock().unwrap().entry(url.to_owned()).or_insert(0) += 1;
        if url == "https://i.ytimg.com/vi/fixture0001/hqdefault.jpg" {
            return Ok(include_bytes!("../fixtures/cover.jpg").to_vec());
        }
        let name = url
            .strip_prefix("https://audio4-1.songsterr.com/1/1/fixture/100/s/")
            .and_then(|file| file.strip_suffix(".opus"))
            .and_then(|track| track.parse::<usize>().ok())
            .filter(|&track| track < stem_count)
            .ok_or_else(|| format!("unexpected fetch: {url}"))?;
        fs::read(inputs.join(format!("{name}.opus"))).map_err(|error| error.to_string())
    };
    let path = convert_with(&song, &request, &get, report).unwrap().path;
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

fn chart_times(path: &Path, parts: usize, first: f64, offset: f64) -> Times {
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

fn span(times: &[f64], count: usize, first: f64, last: f64) {
    assert_eq!(times.len(), count, "{times:?}");
    exact_time(times[0], first);
    exact_time(times[count - 1], last);
}

fn exact_time(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "time {actual}, expected {expected}"
    );
}

fn same_samples(a: &Pcm, b: &Pcm) -> bool {
    a.rate == b.rate
        && a.channels == b.channels
        && a.samples.len() == b.samples.len()
        && a.samples
            .iter()
            .zip(&b.samples)
            .all(|(a, b)| a.to_bits() == b.to_bits())
}

fn check_mix(audio: PackAudio, impulses: &[usize]) {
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

fn repeated_encode_samples_equal() -> bool {
    let pcm = tabpak::audio::decode(&fixtures().join("file.wav")).unwrap();
    let encode_and_decode = || {
        decode(&EncodedAudio {
            data: tabpak::audio::encode_ogg(&pcm).unwrap(),
            codec: Codec::Ogg,
            origin: "repeat encode".into(),
        })
        .unwrap()
    };
    same_samples(&encode_and_decode(), &encode_and_decode())
}

fn check_buffered_stem_samples(inputs: &Path, actual: &PackAudio) {
    use tabpak::audio::{decode_bytes, encode_ogg, mix};

    let read = |index: usize| {
        let bytes = fs::read(inputs.join(format!("{index}.opus"))).unwrap();
        decode_bytes(bytes, "opus").unwrap()
    };
    let (lead, bass, third) = (read(0), read(1), read(2));
    let full = mix(&[&lead, &bass, &third]).unwrap();
    let backing = mix(&[&third]).unwrap();
    assert!(full.peak() <= 0.98, "fixture should use unity gain");
    for (id, pcm) in [
        ("lead", lead),
        ("bass", bass),
        ("backing", backing),
        ("full", full),
    ] {
        let expected = decode(&EncodedAudio {
            data: encode_ogg(&pcm).unwrap(),
            codec: Codec::Ogg,
            origin: id.into(),
        })
        .unwrap();
        assert!(
            same_samples(&actual.stems[id], &expected),
            "{id}: buffered samples differ"
        );
    }
}

#[test]
fn player_tags_match() {
    fn pin(manifest: &DocumentMut, name: &str) -> String {
        manifest["dependencies"][name]["tag"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    let harness = include_str!("../Cargo.toml").parse().unwrap();
    let desktop = include_str!("../../desktop/Cargo.toml").parse().unwrap();
    let tag = pin(&desktop, "qrs-ui");
    assert_eq!(pin(&harness, "qrs-formats"), tag);
    assert_eq!(pin(&harness, "qrs-audio"), tag);
}

#[test]
fn player_loads_an_offline_score_pack() {
    let dir = tempfile::tempdir().unwrap();
    let score = dir.path().join("score.json");
    fs::write(
        &score,
        include_str!("../../tests/fixtures/offline-score.json"),
    )
    .unwrap();
    let audio = fixtures().join("file.wav");
    let args = [
        "convert".into(),
        score.to_str().unwrap().into(),
        "--audio".into(),
        audio.to_str().unwrap().into(),
        "--out".into(),
        dir.path().to_str().unwrap().into(),
    ];
    let get = |url: &str| -> Result<Vec<u8>, String> { panic!("unexpected request: {url}") };
    let path = tabpak::cli::run_with(&args, &get).unwrap();
    let path = Path::new(&path);
    let baseline: Baseline = serde_json::from_str(include_str!("../baseline.json")).unwrap();
    PackAudio::load(path)
        .unwrap()
        .check(&baseline.stems["wav"])
        .unwrap();

    let mut package = Package::open(path, &Keys::default(), None).unwrap();
    assert_eq!(package.arrangements.len(), 2);
    for info in package.arrangements.clone() {
        let arr = package.load_info(&info, 1.0).unwrap();
        assert_eq!(arr.notes.len(), 4);
        assert_eq!(arr.chords.len(), if info.is_bass { 0 } else { 2 });
        exact_time(arr.notes[0].time, 0.125);
    }
}

#[test]
fn exported_packs_match_player_baseline() {
    let baseline: Baseline = serde_json::from_str(include_str!("../baseline.json")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let fixtures = fixtures();
    let plain = export(&fixtures, dir.path(), Source::Songsterr, 0.0, 3);
    let base_times = chart_times(&plain, 2, 0.0, 0.0);
    let base_audio = PackAudio::load(&plain).unwrap();
    base_audio.check(&baseline.stems["songsterr"]).unwrap();
    check_buffered_stem_samples(&fixtures, &base_audio);
    let synth_stats = base_audio.stats();
    for (id, frame) in ["lead", "bass", "backing"].into_iter().zip(SHORT_IMPULSES) {
        assert_eq!(
            synth_stats[id].first_impulse,
            Some(frame),
            "{id} Opus delay"
        );
        assert_eq!(synth_stats[id].last_impulse, Some(frame));
    }
    assert_eq!(synth_stats["lead"].channels, 1);
    assert!(synth_stats["lead"].frames < synth_stats["bass"].frames);
    assert!(synth_stats["bass"].frames < synth_stats["backing"].frames);

    for offset in [0.25, -0.25] {
        let shifted = export(&fixtures, dir.path(), Source::Songsterr, offset, 3);
        let times = chart_times(&shifted, 2, 0.0, offset);
        assert_eq!(
            times.keys().collect::<Vec<_>>(),
            base_times.keys().collect::<Vec<_>>()
        );
        for (key, base) in &base_times {
            assert_eq!(times[key].len(), base.len(), "{key}");
            for (&time, &before) in times[key].iter().zip(base) {
                exact_time(time, before + offset);
            }
        }
        let shifted_audio = PackAudio::load(&shifted).unwrap();
        shifted_audio.check(&synth_stats).unwrap();
        for (id, pcm) in &base_audio.stems {
            assert!(
                same_samples(pcm, &shifted_audio.stems[id]),
                "{id}: offset changed audio"
            );
        }
        check_mix(shifted_audio, &SHORT_IMPULSES);
    }
    check_mix(base_audio, &SHORT_IMPULSES);
    assert_eq!(baseline.stems.len(), 1 + IMPORTS.len());
    for extension in IMPORTS {
        let source = Source::File(fixtures.join(format!("file.{extension}")));
        let path = export(&fixtures, dir.path(), source, 0.0, 0);
        chart_times(&path, 2, 0.5, 0.0);
        let audio = PackAudio::load(&path).unwrap_or_else(|error| panic!("{extension}: {error}"));
        let expected = &baseline.stems[extension];
        audio
            .check(expected)
            .unwrap_or_else(|error| panic!("{extension}: {error}"));
        let full = &expected["full"];
        check_mix(
            audio,
            &[full.first_impulse.unwrap(), full.last_impulse.unwrap()],
        );
    }
    assert_eq!(
        repeated_encode_samples_equal(),
        baseline.repeated_encode_samples_equal
    );
}

#[test]
fn verified_vorbis_keeps_the_input_hash() {
    use sha2::{Digest, Sha256};

    let dir = tempfile::tempdir().unwrap();
    let fixtures = fixtures();
    let input = fixtures.join("copy.ogg");
    let bytes = fs::read(&input).unwrap();
    let decoded = tabpak::audio::decode(&input).unwrap();
    let native = decode(&EncodedAudio {
        data: bytes.clone(),
        codec: Codec::Ogg,
        origin: "song.ogg".into(),
    })
    .unwrap();
    assert_eq!(native.frames(), decoded.channels[0].len(), "copy gate");
    let out = export(&fixtures, dir.path(), Source::File(input), 0.0, 0);
    let mut package = Package::open(&out, &Keys::default(), None).unwrap();
    let payload = qrs_formats::song_audio::song_audio(&mut package, false)
        .unwrap()
        .unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(&payload.data)),
        format!("{:x}", Sha256::digest(&bytes)),
        "Vorbis payload SHA-256"
    );
    let stats = PackAudio::load(&out).unwrap().stats();
    assert_eq!(stats["full"].first_impulse, Some(4000));
    assert_eq!(stats["full"].last_impulse, Some(24000));
}

#[test]
fn concurrent_conversions_replace_the_same_pack() {
    let dir = tempfile::tempdir().unwrap();
    let fixtures = fixtures();
    let other_job = dir.path().join("Test Band - Synthetic Tab.feedpak.part");
    fs::write(&other_job, b"another job's output").unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let convert = || {
            let mut ready = false;
            export_with_report(
                &fixtures,
                dir.path(),
                Source::File(fixtures.join("file.wav")),
                0.0,
                0,
                &mut |step, progress| {
                    if matches!(step, Step::Pack) && progress == 1.0 && !ready {
                        ready = true;
                        barrier.wait();
                    }
                },
            )
        };
        let first = scope.spawn(convert);
        let second = scope.spawn(convert);
        let first = first.join().unwrap();
        let second = second.join().unwrap();
        assert_eq!(first, second);
        PackAudio::load(&first).unwrap();
        assert!(
            matches!(fs::read(other_job), Ok(bytes) if bytes == b"another job's output"),
            "conversion touched another job's temp file"
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    });
}

#[test]
fn fallback_leaves_the_sibling_wav_alone() {
    if tabpak::audio::find_tool("ffmpeg").is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixtures = fixtures();
    let input = dir.path().join("song.au");
    let wav = include_bytes!("../fixtures/file.wav");
    let pcm = &wav[44..];
    let mut au = b".snd".to_vec();
    for field in [24, pcm.len() as u32, 3, 16000, 1] {
        au.extend(field.to_be_bytes());
    }
    au.extend(
        pcm.chunks_exact(2)
            .flat_map(|sample| [sample[1], sample[0]]),
    );
    fs::write(&input, au).unwrap();
    let sibling = dir.path().join("song.decoded.wav");
    fs::write(&sibling, wav).unwrap();
    let out = export(&fixtures, dir.path(), Source::File(input), 0.0, 0);
    assert!(
        matches!(fs::read(sibling), Ok(bytes) if bytes == wav),
        "fallback changed the sibling WAV"
    );
    let baseline: Baseline = serde_json::from_str(include_str!("../baseline.json")).unwrap();
    PackAudio::load(&out)
        .unwrap()
        .check(&baseline.stems["wav"])
        .unwrap();
}

#[test]
fn transcode_keeps_impulses_in_a_short_final_block() {
    let dir = tempfile::tempdir().unwrap();
    let fixtures = fixtures();
    let wav = include_bytes!("../fixtures/file.wav");
    let mut repeated = wav[..44].to_vec();
    let data = wav[44..].repeat(3);
    repeated[4..8].copy_from_slice(&(36 + data.len() as u32).to_le_bytes());
    repeated[40..44].copy_from_slice(&(data.len() as u32).to_le_bytes());
    repeated.extend(data);
    let input = dir.path().join("repeated.wav");
    fs::write(&input, repeated).unwrap();
    let out = export(&fixtures, dir.path(), Source::File(input), 0.0, 0);
    let mut baseline: Baseline = serde_json::from_str(include_str!("../baseline.json")).unwrap();
    let expected = baseline.stems.get_mut("wav").unwrap();
    let full = expected.get_mut("full").unwrap();
    full.last_impulse = full.last_impulse.map(|frame| frame + 2 * full.frames);
    full.frames *= 3;
    PackAudio::load(&out).unwrap().check(expected).unwrap();

    let opus = export(
        &fixtures,
        dir.path(),
        Source::File(fixtures.join("0.opus")),
        0.0,
        0,
    );
    assert_eq!(
        PackAudio::load(&opus).unwrap().stats()["full"],
        baseline.stems["songsterr"]["lead"]
    );
}

#[test]
#[ignore = "times conversion of a generated WAV supplied by TABPAK_BENCH_WAV"]
fn long_single_file_pack() {
    let dir = tempfile::tempdir().unwrap();
    let input = PathBuf::from(std::env::var_os("TABPAK_BENCH_WAV").unwrap());
    let out = export(&fixtures(), dir.path(), Source::File(input), 0.0, 0);
    assert_eq!(tabpak::feedpak::read_saved(&out).unwrap().seconds, 90.0);
}

#[test]
#[ignore = "generates eight long Opus inputs and runs a separate conversion"]
fn long_eight_stem_pack() {
    let dir = tempfile::tempdir().unwrap();
    let fixtures = fixtures();
    let inputs = dir.path().join("inputs");
    assert!(
        Command::new("python3")
            .arg(fixtures.join("generate.py"))
            .arg("--long")
            .arg(&inputs)
            .status()
            .unwrap()
            .success()
    );
    let path = export(
        &inputs,
        &dir.path().join("packs"),
        Source::Songsterr,
        0.0,
        8,
    );
    chart_times(&path, 6, 0.0, 0.0);
    let audio = PackAudio::load(&path).unwrap();
    let stats = audio.stats();
    assert_eq!(stats.len(), 8);
    for (id, stem) in &stats {
        assert_eq!(stem.frames, 90 * RATE as usize, "{id}");
    }
    let impulses: Vec<_> = (1..=8).map(|second| second * RATE as usize).collect();
    for (id, frame) in ["lead", "bass", "rhythm", "bass2", "guitar3", "bass3"]
        .into_iter()
        .zip(&impulses)
    {
        assert_eq!(stats[id].first_impulse, Some(*frame), "{id}");
        assert_eq!(stats[id].last_impulse, Some(*frame), "{id}");
    }
    for (id, first) in [("backing", impulses[6]), ("full", impulses[0])] {
        assert_eq!(stats[id].first_impulse, Some(first));
        assert_eq!(stats[id].last_impulse, impulses.last().copied());
    }
    check_mix(audio, &impulses);
}
