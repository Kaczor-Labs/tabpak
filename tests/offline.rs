use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use tabpak::{cli, convert, feedpak};
use zip::ZipArchive;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn entry(pack: &mut ZipArchive<File>, name: &str) -> String {
    let mut text = String::new();
    pack.by_name(name)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

fn notes(value: &Value) -> Vec<(f64, i64, i64, f64)> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["t"].as_f64().unwrap(),
                n["s"].as_i64().unwrap(),
                n["f"].as_i64().unwrap(),
                n["sus"].as_f64().unwrap(),
            )
        })
        .collect()
}

fn offline_convert(songs_dir: &Path) -> Command {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut command = Command::new(env!("CARGO_BIN_EXE_tabpak"));
    command
        .arg("convert")
        .arg(root.join("tests/fixtures/offline-score.json"))
        .arg("--audio")
        .arg(root.join("harness/fixtures/file.wav"))
        .arg("--out")
        .arg(songs_dir);
    command
}

#[test]
fn cli_rejects_non_finite_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let songs_dir = dir.path().join("songs");
    let outputs = ["NaN", "inf", "-inf"].map(|offset| {
        offline_convert(&songs_dir)
            .args(["--offset", offset])
            .output()
            .unwrap()
    });
    assert_eq!(
        outputs.each_ref().map(|output| output.status.code()),
        [Some(1); 3]
    );
    assert!(!songs_dir.exists());
    for output in outputs {
        assert!(String::from_utf8_lossy(&output.stderr).contains("--offset takes finite seconds"));
    }
}

#[test]
fn conversion_rejects_non_finite_offsets_before_audio() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture: Value =
        serde_json::from_str(include_str!("../harness/fixtures/song.json")).unwrap();
    let song = convert::song_from(
        &fixture["meta"],
        fixture["tracks"].as_array().unwrap().clone(),
        Vec::new(),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    for offset in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let request = convert::Request {
            parts: song.parts_of(None),
            source: convert::Source::File(root.join("harness/fixtures/file.wav")),
            out_dir: dir.path().join("songs"),
            offset,
        };
        let error = convert::convert_with(
            &song,
            &request,
            &|_| panic!("unexpected request"),
            &mut |_, _| {
                panic!("conversion started with offset {offset}");
            },
        )
        .unwrap_err();
        assert_eq!(error, "The offset must be a finite number of seconds.");
        assert!(!request.out_dir.exists());
    }
}

#[test]
fn cli_uses_the_last_only_flag() {
    let dir = tempfile::tempdir().unwrap();
    for (first, last, expected) in [
        ("all", "bass", &["Low strings"][..]),
        ("bass", "all", &["High strings", "Low strings"][..]),
    ] {
        let output = offline_convert(dir.path())
            .args(["--only", first, "--only", last])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let saved = feedpak::list_saved(dir.path());
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].parts, expected, "--only {first} --only {last}");
    }
}

#[test]
fn offline_score_converts_and_appears_in_saved_songs() {
    let dir =
        TempDir(std::env::temp_dir().join(format!("tabpak-offline-test-{}", std::process::id())));
    fs::create_dir(&dir.0).unwrap();
    let score = dir.0.join("score.json");
    let fixture = include_str!("fixtures/offline-score.json");
    fs::write(&score, fixture).unwrap();
    let audio = Path::new(env!("CARGO_MANIFEST_DIR")).join("harness/fixtures/file.wav");
    let mut args = [
        "convert".into(),
        score.to_str().unwrap().into(),
        "--audio".into(),
        audio.to_str().unwrap().into(),
        "--out".into(),
        dir.0.to_str().unwrap().into(),
    ];
    let requests = AtomicUsize::new(0);
    let get = |url: &str| -> Result<Vec<u8>, String> {
        requests.fetch_add(1, Ordering::Relaxed);
        panic!("unexpected request: {url}")
    };
    let run = |args: &[String]| cli::run_with(args, &get);
    let path = run(&args).unwrap_or_else(|message| panic!("{message}"));
    let mut pack = ZipArchive::new(File::open(&path).unwrap()).unwrap();
    let manifest = entry(&mut pack, "manifest.yaml");
    assert!(manifest.contains("tabpak:\n  score_id: \"paper-kites\"\n"));
    assert!(!manifest.contains("songsterr:"));
    assert!(!manifest.contains("cover:"));
    assert!(pack.by_name("stems/full.ogg").is_ok());
    let guitar: Value = serde_json::from_str(&entry(&mut pack, "arrangements/lead.json")).unwrap();
    assert_eq!(
        notes(&guitar["notes"]),
        [
            (0.125, 4, 3, 0.159),
            (0.312, 2, 5, 0.159),
            (0.875, 4, 3, 0.159),
            (1.062, 2, 5, 0.159),
        ]
    );
    assert_eq!(
        guitar["chords"],
        json!([
            {"t": 0.5, "id": 0, "notes": [{"s": 3, "f": 9, "sus": 0.319}, {"s": 4, "f": 7, "sus": 0.319}]},
            {"t": 1.25, "id": 0, "notes": [{"s": 3, "f": 9, "sus": 0.319}, {"s": 4, "f": 7, "sus": 0.319}]}
        ])
    );
    let bass: Value = serde_json::from_str(&entry(&mut pack, "arrangements/bass.json")).unwrap();
    assert_eq!(
        notes(&bass["notes"]),
        [
            (0.125, 0, 2, 0.319),
            (0.5, 1, 4, 0.319),
            (0.875, 0, 2, 0.319),
            (1.25, 1, 4, 0.319),
        ]
    );
    assert_eq!(bass["chords"], json!([]));
    let saved = feedpak::list_saved(&dir.0);
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].path, Path::new(&path));
    assert_eq!(saved[0].title, "Paper Kites");
    assert_eq!(saved[0].artist, "Test Band");
    assert_eq!(saved[0].parts, ["High strings", "Low strings"]);
    assert_eq!(saved[0].song_id, None);
    assert!(!saved[0].songsterr_sound);
    assert!(saved[0].cover.is_none());
    drop(pack);

    let mut document: Value = serde_json::from_str(fixture).unwrap();
    document.as_object_mut().unwrap().remove("sync");
    fs::write(&score, document.to_string()).unwrap();
    let path = run(&args).unwrap();
    let mut pack = ZipArchive::new(File::open(path).unwrap()).unwrap();
    let bass: Value = serde_json::from_str(&entry(&mut pack, "arrangements/bass.json")).unwrap();
    assert_eq!(
        notes(&bass["notes"]),
        [
            (0.0, 0, 2, 0.44),
            (0.5, 1, 4, 0.44),
            (1.0, 0, 2, 0.44),
            (1.5, 1, 4, 0.44),
        ]
    );

    for source in ["recording", "songsterr"] {
        args[3] = source.into();
        assert_eq!(
            run(&args).unwrap_err(),
            "A local score needs its own audio file. Use --audio <file>."
        );
    }

    args[3] = audio.to_str().unwrap().into();
    for (field, value, message) in [
        ("/tabpak_score", json!(2), "score version isn't supported"),
        ("/timing", json!("unknown"), "timing isn't supported"),
        ("/tracks", json!([]), "no guitar or bass part"),
        (
            "/tracks/1/id",
            json!(7),
            "Track id 7 appears more than once",
        ),
        (
            "/tracks/1/data/tuning",
            json!([43, 38, 33]),
            "tuning for 4 to 8 strings",
        ),
        (
            "/tracks/1/data/strings",
            json!(9),
            "string count that doesn't match",
        ),
        (
            "/sync/0",
            json!("0.125"),
            "Every sync time must be a finite number",
        ),
    ] {
        let mut document: Value = serde_json::from_str(fixture).unwrap();
        *document.pointer_mut(field).unwrap() = value;
        fs::write(&score, document.to_string()).unwrap();
        let error = run(&args).unwrap_err();
        assert!(error.contains(message), "{error}");
    }

    let mut document: Value = serde_json::from_str(fixture).unwrap();
    document["sync"] = json!([0.125]);
    fs::write(&score, document.to_string()).unwrap();
    assert_eq!(
        run(&args).unwrap_err(),
        "The score has 1 sync times for 4 played measures. Give each played measure one time."
    );

    File::create(&score)
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    let error = run(&args).unwrap_err();
    assert!(error.contains("larger than 64 MiB"), "{error}");
    assert_eq!(requests.load(Ordering::Relaxed), 0);
}

fn convert_score(
    case: &str,
    edit: impl FnOnce(&mut Value),
    check: impl FnOnce(Result<String, String>),
) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("tabpak-offline-{}-{case}", std::process::id())));
    fs::create_dir(&dir.0).unwrap();
    let mut score: Value =
        serde_json::from_str(include_str!("fixtures/offline-score.json")).unwrap();
    edit(&mut score["tracks"][0]["data"]);
    let path = dir.0.join("score.json");
    fs::write(&path, score.to_string()).unwrap();
    let audio = Path::new(env!("CARGO_MANIFEST_DIR")).join("harness/fixtures/file.wav");
    check(cli::run_with(
        &[
            "convert".into(),
            path.to_str().unwrap().into(),
            "--audio".into(),
            audio.to_str().unwrap().into(),
            "--out".into(),
            dir.0.to_str().unwrap().into(),
        ],
        &|_| panic!("offline conversion made a request"),
    ));
}

#[test]
fn offline_score_rejects_out_of_range_duration() {
    convert_score(
        "duration",
        |track| {
            track["measures"][0]["voices"][0]["beats"][0]["duration"] = json!([i64::MIN, -1]);
        },
        |result| assert!(result.unwrap_err().contains("beat duration")),
    );
}

#[test]
fn offline_score_rejects_overflowing_duration_sum() {
    for (case, feel, tied) in [("tied-sum", "off", true), ("swung-sum", "8th", false)] {
        convert_score(
            case,
            |track| {
                let measure = &mut track["measures"][0];
                measure["tripletFeel"] = json!(feel);
                let beats: Vec<_> = [4093, 4091, 4079, 4073, 4057, 4051]
                    .into_iter()
                    .enumerate()
                    .map(|(i, d)| {
                        json!({"duration": [1, d], "notes": [{"string": 1, "fret": 3, "tie": tied && i != 0}]})
                    })
                    .collect();
                measure["voices"] = json!([{"beats": beats}]);
            },
            |result| {
                let error = result.unwrap_err();
                assert!(
                    error.contains("beat durations exceed the supported range"),
                    "{error}"
                );
            },
        );
    }
}

#[test]
fn offline_score_rejects_oversized_signature() {
    for (case, signature) in [("numerator", [65, 4]), ("denominator", [4, 65])] {
        convert_score(
            case,
            |track| track["measures"][0]["signature"] = json!(signature),
            |result| match result {
                Err(error) => assert!(error.contains("time signature"), "{error}"),
                Ok(path) => {
                    let mut pack = ZipArchive::new(File::open(path).unwrap()).unwrap();
                    let grid: Value =
                        serde_json::from_str(&entry(&mut pack, "song_timeline.json")).unwrap();
                    let count = grid["beats"].as_array().unwrap().len();
                    panic!("oversized time signature was accepted and emitted {count} beats");
                }
            },
        );
    }
}

#[test]
fn offline_score_caps_capo_and_keeps_frets_nonnegative() {
    convert_score(
        "capo",
        |track| {
            track["capo"] = json!(i64::MAX);
            track["measures"][0]["voices"][1]["beats"][1]["notes"][0]["fret"] = json!(-25);
        },
        |result| {
            let mut pack = ZipArchive::new(File::open(result.unwrap()).unwrap()).unwrap();
            let chart: Value =
                serde_json::from_str(&entry(&mut pack, "arrangements/lead.json")).unwrap();
            assert_eq!(chart["capo"], 24);
            assert_eq!(chart["notes"][0]["f"], 27);
            assert_eq!(chart["notes"][1]["f"], 0);
        },
    );
}

#[test]
fn offline_score_rejects_overflowing_tempo_measure() {
    convert_score(
        "tempo",
        |track| {
            track["automations"]["tempo"] = json!([
                {"measure": 1, "bpm": 120},
                {"measure": i64::MIN, "bpm": 100}
            ]);
        },
        |result| assert!(result.unwrap_err().contains("tempo measure")),
    );
}
