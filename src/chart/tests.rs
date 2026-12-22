//! Charts, note times and tuning names of made-up tabs.

use serde_json::{Value, json};

use super::*;
use crate::domain::{Kind, TabTrack};

fn beat(den: i64, string: i64, fret: i64) -> Value {
    json!({"duration": [1, den], "notes": [{"string": string, "fret": fret}]})
}

fn bass(measures: Value) -> Value {
    json!({"strings": 4, "tuning": [43, 38, 33, 26], "instrumentId": 33, "measures": measures})
}

/// A measure of `beats` with more fields of its own.
fn bar(beats: Value, extra: Value) -> Value {
    let mut measure = json!({"voices": [{"beats": beats}]});
    measure
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    measure
}

fn quarters() -> Value {
    json!([beat(4, 3, 5), beat(4, 3, 5), beat(4, 3, 5), beat(4, 3, 5)])
}

fn eighths() -> Value {
    Value::Array(vec![beat(8, 3, 5); 8])
}

fn grace(kind: &str) -> Value {
    json!({"duration": [1, 32], "graceNote": kind, "notes": [{"string": 3, "fret": 5}]})
}

/// A bass tab in 4/4 with this tempo list.
fn tab(measures: Vec<Value>, tempo: Value) -> Value {
    let mut track = bass(Value::Array(measures));
    track["measures"][0]["signature"] = json!([4, 4]);
    track["automations"] = json!({"tempo": tempo});
    track
}

fn at_120() -> Value {
    json!([{"measure": 0, "position": 0, "bpm": 120, "type": 4}])
}

fn checked(track: &Value) -> TabTrack {
    TabTrack::new(Kind::of_track(track).unwrap(), track.clone()).unwrap()
}

fn chart_at(track: &Value, starts: &[f64], name: &str) -> Chart {
    let tab = checked(track);
    Chart::build(&tab, &TimingGrid::of(&tab).unwrap(), starts, name).unwrap()
}

/// The play order, the bar lines and the note times of a tab at its own tempo: what a pack with
/// Songsterr's sound gets.
fn played(track: &Value) -> (Vec<usize>, Vec<f64>, Vec<f64>) {
    let tab = checked(track);
    let grid = TimingGrid::of(&tab).unwrap();
    let (starts, _) = slot_times(&grid.nominal(), &[]);
    let times = Chart::build(&tab, &grid, &starts, "Bass")
        .unwrap()
        .event_times();
    (grid.order, starts, times)
}

/// The times in the tests below are the ones Songsterr's own player gives the same tab, to the millisecond.
#[track_caller]
fn assert_times(got: &[f64], want: &[f64]) {
    assert!(
        got.len() == want.len() && got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.0015),
        "got {got:?}, want {want:?}"
    );
}

#[test]
fn the_tempo_is_the_tabs_tempo_list_not_a_beats_own() {
    let mut second = quarters();
    second[0]["tempo"] = json!({"bpm": 60, "type": 4});
    let track = tab(
        vec![bar(quarters(), json!({})), bar(second, json!({}))],
        json!([{"measure": 0, "position": 0, "bpm": 135, "type": 4}]),
    );
    assert_times(&played(&track).1, &[0.0, 1.778, 3.556]);
    // a tab without a tempo list plays at 100
    let mut bare = track;
    bare.as_object_mut().unwrap().remove("automations");
    assert_times(&played(&bare).1, &[0.0, 2.4, 4.8]);
}

#[test]
fn tempo_measures_count_from_the_first_entrys_measure() {
    let tempo = json!([{"measure": 1, "position": 0, "bpm": 120, "type": 4}, {"measure": 2, "position": 0, "bpm": 60, "type": 4}]);
    let track = tab(vec![bar(quarters(), json!({})); 3], tempo);
    assert_times(&played(&track).1, &[0.0, 2.0, 6.0, 10.0]);
}

#[test]
fn tempo_counts_eighths_halves_and_dotted_notes_and_drops_the_fraction() {
    // 200 eighths, 40 halves and 100 dotted quarters a minute; 181 eighths a minute is 90 quarters, not 90.5
    let tempo = json!([
        {"measure": 0, "position": 0, "bpm": 200, "type": 8},
        {"measure": 1, "position": 0, "bpm": 40, "type": 2},
        {"measure": 2, "position": 0, "bpm": 100, "type": 4, "dotted": true},
        {"measure": 3, "position": 0, "bpm": 181, "type": 8},
    ]);
    let track = tab(vec![bar(quarters(), json!({})); 4], tempo);
    assert_times(&played(&track).1, &[0.0, 2.4, 5.4, 7.0, 9.667]);
}

#[test]
fn a_tempo_change_inside_a_measure_moves_the_notes_after_it() {
    let tempo = json!([{"measure": 0, "position": 0, "bpm": 120, "type": 4}, {"measure": 0, "position": 1920, "bpm": 60, "type": 4}]);
    let track = tab(vec![bar(quarters(), json!({})); 2], tempo);
    assert_times(&played(&track).2, &[0.0, 0.5, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
}

#[test]
fn a_gradual_tempo_change_goes_in_steps_of_a_quarter_note() {
    let tempo = json!([{"measure": 0, "position": 0, "bpm": 100, "type": 4}, {"measure": 1, "position": 0, "bpm": 140, "type": 4, "linear": true}]);
    let mut track = tab(vec![bar(quarters(), json!({})); 2], tempo);
    track["automations"]["gradualTempo"] = json!(true);
    assert_times(
        &played(&track).2,
        &[0.0, 0.6, 1.145, 1.645, 2.107, 2.536, 2.964, 3.393],
    );
}

#[test]
fn a_fermata_slows_its_beat() {
    let mut track = tab(vec![bar(quarters(), json!({})); 2], at_120());
    track["automations"]["fermata"] = json!([{"measure": 0, "position": 2880, "length": 0.5}]);
    assert_times(
        &played(&track).2,
        &[0.0, 0.5, 1.0, 1.5, 2.382, 2.882, 3.382, 3.882],
    );
}

#[test]
fn swing_plays_pairs_long_short_until_it_is_switched_off() {
    let mixed = json!([
        beat(8, 3, 5),
        beat(16, 3, 5),
        beat(16, 3, 5),
        beat(4, 3, 5),
        beat(8, 3, 5),
        beat(8, 3, 5),
        beat(4, 3, 5)
    ]);
    let track = tab(
        vec![
            bar(eighths(), json!({"tripletFeel": "8th"})),
            bar(mixed, json!({})),
            bar(eighths(), json!({"tripletFeel": "off"})),
        ],
        at_120(),
    );
    let want = [
        0.0, 0.333, 0.5, 0.833, 1.0, 1.333, 1.5, 1.833, 2.0, 2.25, 2.375, 2.5, 3.0, 3.333, 3.5,
        4.0, 4.25, 4.5, 4.75, 5.0, 5.25, 5.5, 5.75,
    ];
    assert_times(&played(&track).2, &want);
}

#[test]
fn a_pickup_measure_is_as_long_as_its_notes_only_when_the_tab_says_so() {
    let mut track = tab(
        vec![
            bar(json!([beat(4, 3, 5)]), json!({})),
            bar(quarters(), json!({})),
        ],
        at_120(),
    );
    assert_times(&played(&track).1, &[0.0, 2.0, 4.0]);
    track["anacrusis"] = json!(true);
    let (_, starts, times) = played(&track);
    assert_times(&starts, &[0.0, 0.5, 2.5]);
    assert_times(&times, &[0.0, 0.5, 1.0, 1.5, 2.0]);
}

#[test]
fn a_note_written_past_the_bar_line_does_not_stretch_the_measure() {
    let mut five = quarters();
    five.as_array_mut().unwrap().push(beat(4, 1, 2));
    let track = tab(
        vec![bar(five, json!({})), bar(quarters(), json!({}))],
        at_120(),
    );
    let (_, starts, times) = played(&track);
    assert_times(&starts, &[0.0, 2.0, 4.0]);
    assert_times(&times, &[0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5]);
}

#[test]
fn grace_notes_take_their_time_from_the_note_they_lean_on() {
    // on the beat: the grace note sits on the beat and pushes its note later; before the beat: it ends
    // on the beat, also across a bar line
    let first = json!([
        beat(4, 3, 5),
        grace("onBeat"),
        beat(4, 3, 5),
        grace("beforeBeat"),
        beat(4, 3, 5),
        beat(4, 3, 5)
    ]);
    let mut second = quarters();
    second
        .as_array_mut()
        .unwrap()
        .insert(0, grace("beforeBeat"));
    let track = tab(
        vec![bar(first, json!({})), bar(second, json!({}))],
        at_120(),
    );
    assert_times(
        &played(&track).2,
        &[0.0, 0.5, 0.562, 0.938, 1.0, 1.5, 1.938, 2.0, 2.5, 3.0, 3.5],
    );
}

#[test]
fn the_tempo_follows_the_playing_through_repeats() {
    let tempo = json!([{"measure": 0, "position": 0, "bpm": 120, "type": 4}, {"measure": 1, "position": 0, "bpm": 240, "type": 4}, {"measure": 2, "position": 0, "bpm": 60, "type": 4}]);
    // a repeat sign with no opening sign goes back to the start
    let track = tab(
        vec![
            bar(quarters(), json!({})),
            bar(quarters(), json!({"repeat": 2})),
            bar(quarters(), json!({})),
        ],
        tempo.clone(),
    );
    let (order, starts, _) = played(&track);
    assert_eq!(order, vec![0, 1, 0, 1, 2]);
    assert_times(&starts, &[0.0, 2.0, 3.0, 5.0, 6.0, 10.0]);
    // first and second endings
    let track = tab(
        vec![
            bar(quarters(), json!({"repeatStart": true})),
            bar(quarters(), json!({"alternateEnding": [1], "repeat": 2})),
            bar(quarters(), json!({"alternateEnding": [2]})),
        ],
        tempo,
    );
    let (order, starts, _) = played(&track);
    assert_eq!(order, vec![0, 1, 0, 2]);
    assert_times(&starts, &[0.0, 2.0, 3.0, 5.0, 9.0]);
}

#[test]
fn sync_points_place_measures_and_share_out_a_merged_gap() {
    // one point per measure
    let (starts, unsynced) = slot_times(&[2.0, 2.0, 2.0], &[1.0, 3.1, 5.0]);
    assert_eq!(unsynced, 0);
    assert_eq!(&starts[..3], &[1.0, 3.1, 5.0]);
    assert!((starts[3] - 7.0).abs() < 0.11);
    // three plays of the first measure under one point
    let (starts, unsynced) = slot_times(&[2.0; 5], &[0.0, 6.3, 8.3]);
    assert_eq!(unsynced, 0);
    assert!((starts[1] - 2.1).abs() < 1e-9 && (starts[2] - 4.2).abs() < 1e-9);
    assert_eq!((starts[3], starts[4]), (6.3, 8.3));
    // measures past the last point follow the tab's tempo
    let (starts, unsynced) = slot_times(&[2.0; 4], &[0.0, 2.0]);
    assert_eq!((unsynced, starts), (2, vec![0.0, 2.0, 4.0, 6.0, 8.0]));
    // no points: the tab's own tempo
    assert_eq!(slot_times(&[2.0, 1.0], &[]).0, vec![0.0, 2.0, 3.0]);
}

#[test]
fn notes_land_on_their_strings_and_ties_lengthen() {
    let track = bass(json!([{"signature": [4, 4], "voices": [{"beats": [
        beat(4, 3, 8),
        {"duration": [1, 4], "notes": [{"string": 3, "fret": 8, "tie": true}]},
        beat(4, 1, 5),
        {"duration": [1, 4], "notes": [{"rest": true}], "rest": true},
    ]}]}]));
    let chart = chart_at(&track, &[10.0, 14.0], "Bass");
    assert_eq!(chart.count(), 2);
    let chart = chart.to_json();
    assert_eq!(chart["tuning"], json!([-2, 0, 0, 0]));
    let notes = chart["notes"].as_array().unwrap();
    // Songsterr's string 3 of 4 is the lowest: feedpak string 0. Two tied quarters ring for two beats.
    assert_eq!(
        (
            notes[0]["t"].as_f64(),
            notes[0]["s"].as_i64(),
            notes[0]["f"].as_i64()
        ),
        (Some(10.0), Some(0), Some(8))
    );
    assert_eq!(notes[0]["sus"], json!(1.94));
    assert_eq!(
        (notes[1]["t"].as_f64(), notes[1]["s"].as_i64()),
        (Some(12.0), Some(2))
    );
    assert_eq!(
        chart["anchors"],
        json!([{"time": 0.0, "fret": 5, "width": 4}])
    );
}

#[test]
fn hammer_ons_slides_and_chords() {
    let track = json!({"strings": 6, "tuning": [64, 59, 55, 50, 45, 40], "instrumentId": 30, "measures": [
        {"signature": [4, 4], "voices": [{"beats": [
            {"duration": [1, 4], "notes": [{"string": 5, "fret": 3, "hp": true}]},
            {"duration": [1, 4], "notes": [{"string": 5, "fret": 5, "slide": "shift"}]},
            {"duration": [1, 4], "notes": [{"string": 5, "fret": 7}], "palmMute": true},
            {"duration": [1, 8], "chord": {"text": "E5"}, "notes": [{"string": 5, "fret": 0}, {"string": 4, "fret": 2}]},
            {"duration": [1, 8], "chord": {"text": "E5"}, "notes": [{"string": 5, "fret": 0}, {"string": 4, "fret": 2}]},
        ]}]},
    ]});
    let chart = chart_at(&track, &[0.0, 4.0], "Lead");
    assert_eq!(chart.count(), 5);
    let chart = chart.to_json();
    let notes = chart["notes"].as_array().unwrap();
    // feedpak's fields in feedpak's order
    assert_eq!(
        notes[1].to_string(),
        r#"{"t":1.0,"s":0,"f":5,"sl":7,"ho":true,"sus":1.0}"#
    );
    assert_eq!(
        (notes[1]["sl"].as_i64(), notes[1]["sus"].as_f64()),
        (Some(7), Some(1.0))
    );
    assert_eq!(notes[2]["pm"], json!(true));
    let chords = chart["chords"].as_array().unwrap();
    assert_eq!(
        chart["templates"][0]["frets"],
        json!([0, 2, -1, -1, -1, -1])
    );
    assert_eq!(chart["templates"][0]["name"], json!("E5"));
    assert_eq!(
        (chords[0].get("hd"), chords[1]["hd"].as_bool()),
        (None, Some(true))
    );
    assert_eq!(
        chart["handshapes"],
        json!([{"chord_id": 0, "start_time": 3.0, "end_time": 4.0}])
    );
}

#[test]
fn tunings_have_names() {
    assert_eq!(tuning_name(&[0, 0, 0, 0], Kind::Bass), "E standard");
    assert_eq!(tuning_name(&[-2, 0, 0, 0], Kind::Bass), "Drop D");
    assert_eq!(tuning_name(&[-1; 6], Kind::Guitar), "Eb standard");
    assert_eq!(
        tuning_name(&[-2, -2, -2, -2, -2, -2], Kind::Guitar),
        "D standard"
    );
    assert_eq!(
        tuning_name(&[-2, 0, 0, 0, -2, -2], Kind::Guitar),
        "D A D G A D"
    );
}

#[test]
fn the_grid_counts_beats_per_measure() {
    let track = bass(json!([
        {"signature": [3, 4], "voices": [{"beats": [{"duration": [3, 4], "notes": [{"rest": true}]}]}]},
    ]));
    let mut track = track;
    track["automations"] = json!({"tempo": [{"measure": 0, "position": 0, "bpm": 90, "type": 4}]});
    let slots = TimingGrid::of(&checked(&track)).unwrap().slots;
    assert_eq!(
        (slots[0].sig, slots[0].seconds, slots[0].bpm),
        ([3, 4], 2.0, 90.0)
    );
    let grid = timeline(&slots, &[0.0, 3.0], Vec::new());
    assert_eq!(
        grid["beats"],
        json!([{"time": 0.0, "measure": 1}, {"time": 1.0, "measure": -1}, {"time": 2.0, "measure": -1}])
    );
    assert_eq!(grid["tempos"], json!([{"time": 0.0, "bpm": 90.0}]));
}
