//! The song's beat grid and sections, and how busy each part is.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::timing::Slot;
use super::{round_to, round3};
use crate::domain::{TabTrack, beats, measures, truthy, voices};

/// Sections from Songsterr's measure markers; when it has none, from the few text notes on beats.
pub fn section_marks(tracks: &[&TabTrack], order: &[usize], starts: &[f64]) -> Vec<Value> {
    let mut marks: Vec<Option<String>> = vec![None; order.len()];
    let text_of = |v: &Value| {
        v["text"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    for track in tracks {
        let ms = measures(track.raw());
        for (slot, &idx) in order.iter().enumerate() {
            if marks[slot].is_none()
                && let Some(m) = ms.get(idx)
            {
                marks[slot] = text_of(&m["marker"]);
            }
        }
    }
    if marks.iter().all(Option::is_none) {
        for track in tracks {
            let ms = measures(track.raw());
            for (slot, &idx) in order.iter().enumerate() {
                if marks[slot].is_some() {
                    continue;
                }
                let Some(m) = ms.get(idx) else { continue };
                marks[slot] = voices(m)
                    .iter()
                    .flat_map(beats)
                    .find_map(|b| text_of(&b["text"]));
            }
        }
        let mut distinct: Vec<&String> = marks.iter().flatten().collect();
        distinct.sort();
        distinct.dedup();
        if distinct.len() > 12 {
            marks.fill(None); // that many are lyrics or playing hints, not sections
        }
    }
    let mut seen: HashMap<String, i64> = HashMap::new();
    let mut out = Vec::new();
    for (slot, name) in marks.into_iter().enumerate() {
        if let Some(name) = name {
            let number = seen.entry(name.clone()).or_insert(0);
            *number += 1;
            out.push(json!({"name": name, "number": *number, "time": round3(starts[slot])}));
        }
    }
    out
}

/// The song's grid: tempo and time-signature changes, every beat, the sections.
pub fn timeline(slots: &[Slot], starts: &[f64], sections: Vec<Value>) -> Value {
    let mut beats: Vec<Value> = Vec::new();
    let mut tempos: Vec<(f64, f64)> = Vec::new();
    let mut signatures: Vec<(f64, [i64; 2])> = Vec::new();
    for (slot, m) in slots.iter().enumerate() {
        let (t0, t1) = (starts[slot], starts[slot + 1]);
        // a pickup measure is shorter than its signature: it gets only the beats that start inside it
        let unit = 1.0 / m.sig[1].max(1) as f64;
        let count = if m.length > 0.0 {
            ((m.length / unit - 1e-9).ceil() as i64).clamp(1, m.sig[0].max(1))
        } else {
            1
        };
        for k in 0..count {
            let place = if m.length > 0.0 {
                k as f64 * unit / m.length
            } else {
                0.0
            };
            let time = round3(t0 + (t1 - t0) * m.time_at(place));
            beats.push(json!({"time": time, "measure": if k == 0 { slot as i64 + 1 } else { -1 }}));
        }
        if tempos
            .last()
            .is_none_or(|last| (last.1 - m.bpm).abs() > 0.01)
        {
            tempos.push((
                if tempos.is_empty() { 0.0 } else { round3(t0) },
                round_to(m.bpm, 2),
            ));
        }
        if signatures.last().is_none_or(|last| last.1 != m.sig) {
            signatures.push((
                if signatures.is_empty() {
                    0.0
                } else {
                    round3(t0)
                },
                m.sig,
            ));
        }
    }
    json!({
        "version": 1,
        "tempos": tempos.iter().map(|(time, bpm)| json!({"time": time, "bpm": bpm})).collect::<Vec<_>>(),
        "time_signatures": signatures.iter().map(|(time, ts)| json!({"time": time, "ts": ts})).collect::<Vec<_>>(),
        "beats": beats,
        "sections": sections,
    })
}

/// How busy a track is in each played measure, 0 to 1: the strip that shows where an instrument plays.
pub fn density(track: &TabTrack, order: &[usize]) -> Vec<f32> {
    let ms = measures(track.raw());
    let counts: Vec<usize> = order
        .iter()
        .map(|&idx| {
            voices(&ms[idx])
                .iter()
                .flat_map(beats)
                .filter(|b| {
                    b["notes"].as_array().is_some_and(|ns| {
                        ns.iter().any(|n| !truthy(&n["rest"]) && !truthy(&n["tie"]))
                    })
                })
                .count()
        })
        .collect();
    let top = counts.iter().copied().max().unwrap_or(0).max(1) as f32;
    counts.iter().map(|c| *c as f32 / top).collect()
}
