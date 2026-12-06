//! Tunings: semitones from standard tuning, and their names.

use crate::domain::{Kind, TabTrack};

/// Semitones from standard tuning, lowest string first (Songsterr lists the highest first).
pub fn tuning_offsets(track: &TabTrack) -> Vec<i64> {
    let open = track.kind.open_strings();
    track
        .tuning
        .iter()
        .rev()
        .zip(open)
        .map(|(note, open)| note - open)
        .collect()
}

/// "Drop D", "E standard", "Eb standard", or the open strings low to high.
pub fn tuning_name(offsets: &[i64], kind: Kind) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
    ];
    let open = kind.open_strings();
    let note = |i: usize| NAMES[(open[i] + offsets[i]).rem_euclid(12) as usize];
    let Some(&first) = offsets.first() else {
        return String::new();
    };
    if offsets.iter().all(|o| *o == first) {
        return format!("{} standard", note(0));
    }
    if offsets[1..].iter().all(|o| *o == offsets[1]) && first == offsets[1] - 2 {
        return format!("Drop {}", note(0));
    }
    (0..offsets.len()).map(note).collect::<Vec<_>>().join(" ")
}
