use std::collections::BTreeMap;

use serde_json::json;
use tabpak::audio::{Pcm, encode_ogg};
use tabpak::feedpak::{
    CompressionMethod::{Deflated, Stored},
    Entry, VERSION, write_zip, yaml,
};
use tabpak_harness::{PackAudio, StemStats};

const RATE: u32 = 48_000;

fn validate_broken_pack(file: Option<Vec<u8>>) -> Result<(), String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.feedpak");
    let manifest = json!({
        "feedpak_version": VERSION,
        "duration": 2.0,
        "stems": [
            {"id": "lead", "file": "stems/lead.ogg", "default": true},
            {"id": "full", "file": "stems/full.ogg", "default": false},
        ],
    });
    let mut files = vec![
        Entry::bytes("manifest.yaml", Deflated, yaml(&manifest).into_bytes()),
        Entry::bytes("stems/full.ogg", Stored, signal(2)),
    ];
    if let Some(file) = file {
        files.push(Entry::bytes("stems/lead.ogg", Stored, file));
    }
    write_zip(&path, files).unwrap();

    let expected = ["lead", "full"]
        .into_iter()
        .map(|id| {
            (
                id.to_owned(),
                StemStats {
                    rate: RATE,
                    channels: 1,
                    frames: 2 * RATE as usize,
                    first_impulse: None,
                    last_impulse: None,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    PackAudio::load(&path)?.check(&expected)
}

fn signal(seconds: usize) -> Vec<u8> {
    let mut noise = 1u32;
    let channel = (0..seconds * RATE as usize)
        .map(|_| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (f32::from((noise >> 16) as u16) / 32768.0 - 1.0) * 0.02
        })
        .collect();
    encode_ogg(&Pcm {
        rate: RATE,
        channels: vec![channel],
    })
    .unwrap()
}

#[test]
fn missing_stem_file() {
    let error = validate_broken_pack(None).unwrap_err();
    assert_eq!(error, "lead: player did not resolve stems/lead.ogg");
}

#[test]
fn truncated_ogg() {
    let mut ogg = signal(2);
    ogg.truncate(64);
    let error = validate_broken_pack(Some(ogg)).unwrap_err();
    assert!(error.starts_with("lead: Ogg Vorbis:"), "{error}");
}

#[test]
fn stem_one_second_short() {
    let error = validate_broken_pack(Some(signal(1))).unwrap_err();
    assert!(error.starts_with("lead: expected StemStats"), "{error}");
    assert!(
        error.contains("frames: 96000") && error.contains("frames: 48000"),
        "{error}"
    );
}
