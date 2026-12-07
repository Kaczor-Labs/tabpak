//! The converter's timing against Songsterr's own player on random well-formed tabs. Each line of
//! `tests/golden/timing.jsonl` holds a made-up tab and the play order, the bar lines and the note times
//! (seconds) Songsterr's player gives it. The numbers are measured, not written: when a line fails, the
//! converter changed.

use serde_json::Value;
use tabpak::chart::{self, Chart, TimingGrid};
use tabpak::domain::{Kind, TabTrack};

/// Songsterr's times are kept to the millisecond.
const TOLERANCE: f64 = 0.0015;

fn floats(v: &Value) -> Vec<f64> {
    v.as_array()
        .expect("a list")
        .iter()
        .map(|x| x.as_f64().expect("a number"))
        .collect()
}

fn all_near(times: &[f64], pool: &[f64]) -> bool {
    times
        .iter()
        .all(|t| pool.iter().any(|p| (p - t).abs() <= TOLERANCE))
}

#[test]
fn timing_matches_songsterrs_player_on_the_golden_tabs() {
    let lines: Vec<&str> = include_str!("golden/timing.jsonl").lines().collect();
    let mut wrong = Vec::new();
    for (number, line) in lines.iter().enumerate() {
        let case: Value = serde_json::from_str(line).expect("a golden line is JSON");
        let tab = &case["tab"];
        let kind = Kind::of_track(tab).expect("a golden tab is a guitar or bass track");
        let track = TabTrack::new(kind, tab.clone()).expect("a golden tab is well formed");
        let grid = TimingGrid::of(&track).unwrap();
        let want_order: Vec<usize> = case["order"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|x| x.as_u64().expect("a number") as usize)
            .collect();
        if grid.order != want_order {
            wrong.push(format!("line {}: play order", number + 1));
            continue;
        }
        let (starts, _) = chart::slot_times(&grid.nominal(), &[]);
        let times = Chart::build(&track, &grid, &starts, "Guitar")
            .unwrap()
            .event_times();
        let (want_starts, want_notes) = (floats(&case["starts"]), floats(&case["notes"]));
        if starts.len() != want_starts.len()
            || starts
                .iter()
                .zip(&want_starts)
                .any(|(a, b)| (a - b).abs() > TOLERANCE)
        {
            wrong.push(format!("line {}: bar lines", number + 1));
        } else if !all_near(&times, &want_notes) || !all_near(&want_notes, &times) {
            wrong.push(format!("line {}: note times", number + 1));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} golden tabs differ: {}",
        wrong.len(),
        lines.len(),
        wrong.join("; ")
    );
}
