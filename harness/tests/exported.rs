use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use qrs_audio::decode::Pcm;
use qrs_formats::{Keys, Package};
use serde::Deserialize;
use tabpak::convert::{Source, Step};
use tabpak::http::HttpError;
use tabpak_harness::{
    PackAudio, StemStats, chart_times, check_mix, exact_time, export, export_with_report, fixtures,
};

const IMPORTS: [&str; 5] = ["wav", "flac", "ogg", "mp3", "m4a"];
const SHORT_IMPULSES: [usize; 3] = [24_000, 48_000, 72_000];

#[derive(Deserialize)]
struct Baseline {
    stems: BTreeMap<String, BTreeMap<String, StemStats>>,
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
    let get = |url: &str| -> Result<Vec<u8>, HttpError> { panic!("unexpected request: {url}") };
    let path = tabpak::cli::run(&args, &get).unwrap();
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
}

#[test]
fn verified_vorbis_keeps_the_input_hash() {
    use sha2::{Digest, Sha256};

    let dir = tempfile::tempdir().unwrap();
    let fixtures = fixtures();
    let input = fixtures.join("copy.ogg");
    let bytes = fs::read(&input).unwrap();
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
                    // both jobs start writing the same pack together
                    if matches!(step, Step::Pack) && progress == 0.0 && !ready {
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
    assert!(
        tabpak::host::find_tool("ffmpeg").is_some(),
        "this test needs ffmpeg on the PATH"
    );
    let dir = tempfile::tempdir().unwrap();
    let fixtures = fixtures();
    let input = dir.path().join("song.au");
    let wav = include_bytes!("../../tests/fixtures/file.wav");
    let pcm = &wav[44..];
    let mut au = b".snd".to_vec();
    for field in [24, pcm.len() as u32, 3, 16000, 1] {
        au.extend(field.to_be_bytes());
    }
    // the WAV's little-endian samples, big-endian as .au wants them
    au.extend(pcm.as_chunks::<2>().0.iter().flat_map(|&[lo, hi]| [hi, lo]));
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
    let wav = include_bytes!("../../tests/fixtures/file.wav");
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
