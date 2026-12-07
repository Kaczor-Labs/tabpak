//! A long job, run by hand: eight 90-second Opus stems through one conversion, checked with quickRS's player.
//! `cargo run --release -p tabpak-harness --example long_eight_stem_pack`. Needs Python and FFmpeg.

use std::process::Command;
use std::time::Instant;

use tabpak::convert::Source;
use tabpak_harness::{PackAudio, chart_times, check_mix, export, fixtures};

const RATE: usize = 48_000;

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let inputs = dir.path().join("inputs");
    assert!(
        Command::new("python3")
            .arg(fixtures().join("generate.py"))
            .arg("--long")
            .arg(&inputs)
            .status()
            .unwrap()
            .success(),
        "the long inputs generate"
    );
    let started = Instant::now();
    let path = export(
        &inputs,
        &dir.path().join("packs"),
        Source::Songsterr,
        0.0,
        8,
    );
    let took = started.elapsed();
    chart_times(&path, 6, 0.0, 0.0);
    let audio = PackAudio::load(&path).unwrap();
    let stats = audio.stats();
    assert_eq!(stats.len(), 8);
    for (id, stem) in &stats {
        assert_eq!(stem.frames, 90 * RATE, "{id}");
    }
    let impulses: Vec<_> = (1..=8).map(|second| second * RATE).collect();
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
    println!(
        "eight stems converted in {:.1} s and checked",
        took.as_secs_f64()
    );
}
