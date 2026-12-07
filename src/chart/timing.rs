//! When each measure plays at the tab's own tempo, by the rules of Songsterr's own player: repeats written
//! out, the tempo list with its fermatas and gradual changes, swing, grace notes and pickup measures.

use std::collections::HashMap;

use serde_json::Value;

use super::DurationOverflow;
use super::frac::Frac;
use crate::domain::{TabTrack, beats, measures, truthy, voices};

/// A track's timing at the tab's own tempo, worked out once: its play order, each written measure's time
/// signature and swing, and each played measure's slot.
#[derive(Clone, Debug)]
pub struct TimingGrid {
    pub order: Vec<usize>,
    pub slots: Vec<Slot>,
    pub(super) sigs: Vec<[i64; 2]>,
    pub(super) feels: Vec<Option<Feel>>,
}

impl TimingGrid {
    pub fn of(track: &TabTrack) -> Result<TimingGrid, DurationOverflow> {
        TimingGrid::new(track, play_order(track))
    }

    /// The grid for a play order from [`play_order`].
    pub fn new(track: &TabTrack, order: Vec<usize>) -> Result<TimingGrid, DurationOverflow> {
        let raw = track.raw();
        let (sigs, feels) = (signatures(raw), feels(raw));
        let lengths = measure_lengths(raw, &sigs, &feels)?;
        let slots = walk(raw, &order, &sigs, &lengths);
        Ok(TimingGrid {
            order,
            slots,
            sigs,
            feels,
        })
    }

    /// How long each played measure lasts at the tab's own tempo.
    pub fn nominal(&self) -> Vec<f64> {
        self.slots.iter().map(|slot| slot.seconds).collect()
    }
}

/// Measure indexes in the order they are played.
pub fn play_order(track: &TabTrack) -> Vec<usize> {
    unroll(track.raw())
}

/// The time signature of every written measure: its own, else the one before it, else 4/4.
fn signatures(track: &Value) -> Vec<[i64; 2]> {
    let mut sig = [4i64, 4];
    measures(track)
        .iter()
        .map(|m| {
            if let (Some(n), Some(d)) = (m["signature"][0].as_i64(), m["signature"][1].as_i64())
                && n > 0
                && d > 0
            {
                sig = [n, d];
            }
            sig
        })
        .collect()
}

fn endings_of(measure: &Value) -> Vec<i64> {
    match &measure["alternateEnding"] {
        Value::Number(n) => n.as_i64().into_iter().collect(),
        Value::Array(a) => a.iter().filter_map(Value::as_i64).collect(),
        _ => Vec::new(),
    }
}

/// How many times a repeat sign plays its section; Songsterr's player stops counting at 32.
fn plays(measure: &Value) -> i64 {
    measure["repeat"].as_i64().unwrap_or(0).clamp(0, 32)
}

/// A repeated stretch of the tab: where it opens and closes, and the measure each numbered ending starts at.
struct Section {
    start: usize,
    end: usize,
    endings: HashMap<i64, usize>,
}

/// Measure indexes in the order they are played: repeats and numbered endings written out, by the rules of
/// Songsterr's own player (a repeat sign with no opening sign repeats from the first measure).
fn unroll(track: &Value) -> Vec<usize> {
    let ms = measures(track);
    let mut sections: Vec<Section> = Vec::new();
    let mut of: Vec<Option<usize>> = vec![None; ms.len()];
    let mut open = false;
    for (i, m) in ms.iter().enumerate() {
        if truthy(&m["repeatStart"]) {
            sections.push(Section {
                start: i,
                end: 0,
                endings: HashMap::new(),
            });
            open = true;
        }
        let endings = endings_of(m);
        if let Some(last) = sections.len().checked_sub(1)
            && (open || !endings.is_empty())
        {
            of[i] = Some(last);
            sections[last]
                .endings
                .extend(endings.iter().map(|e| (*e, i)));
        }
        if plays(m) > 0 {
            if sections.is_empty() {
                sections.push(Section {
                    start: 0,
                    end: 0,
                    endings: endings.iter().map(|e| (*e, i)).collect(),
                });
                of[..=i].fill(Some(0));
            }
            let last = sections.len() - 1;
            sections[last].end = i;
            open = false;
        }
    }

    let (mut order, mut i) = (Vec::new(), 0usize);
    // the section being played, which pass of it this is, and whether a numbered ending is under way
    let (mut current, mut pass, mut in_ending) = (None::<usize>, 0i64, false);
    while i < ms.len() && order.len() < 100_000 {
        order.push(i);
        if let Some(c) = of[i]
            && sections[c].start == i
            && current.is_none_or(|r| sections[r].start != i)
            && sections[c].end >= sections[c].start
        {
            current = Some(c);
            pass = 1;
        }
        let Some(section) = current.map(|r| &sections[r]) else {
            i += 1;
            continue;
        };
        if pass < plays(&ms[i]) {
            i = section.start;
            pass += 1;
            in_ending = false;
            continue;
        }
        i += 1;
        if i < ms.len() {
            let endings = endings_of(&ms[i]);
            if endings.contains(&pass) {
                in_ending = true;
            } else if !endings.is_empty() && in_ending {
                i = section.start;
                pass += 1;
                in_ending = false;
            } else if !endings.is_empty() {
                let own = section.endings.get(&pass).copied().filter(|at| *at != 0);
                i = own.unwrap_or(if pass < plays(&ms[section.end]) {
                    section.end
                } else {
                    section.end + 1
                });
                in_ending = true;
            }
            if i > section.end {
                current = None;
                pass = 0;
            }
        }
    }
    order
}

/// One played measure: its time signature, its length in whole notes, how long it lasts at the tab's own tempo
/// and the quarter-note bpm at its start.
#[derive(Clone, Debug)]
pub struct Slot {
    pub sig: [i64; 2],
    pub length: f64,
    pub seconds: f64,
    pub bpm: f64,
    /// Where the tempo changes inside the measure: (how far into the measure, how far into its time), both
    /// 0 to 1, from (0, 0) to (1, 1). Empty when the measure runs at one tempo.
    pub warp: Vec<(f64, f64)>,
}

impl Slot {
    /// How far into the measure's time a place in the measure is, both 0 to 1. A place before the measure or
    /// past its end runs on at the tempo of the measure's nearest part.
    pub fn time_at(&self, place: f64) -> f64 {
        if self.warp.len() < 2 {
            return place;
        }
        let last = self.warp.len() - 1;
        let k = self
            .warp
            .iter()
            .position(|(x, _)| *x >= place)
            .unwrap_or(last)
            .clamp(1, last);
        let ((x0, y0), (x1, y1)) = (self.warp[k - 1], self.warp[k]);
        if x1 > x0 {
            y0 + (y1 - y0) * (place - x0) / (x1 - x0)
        } else {
            y1
        }
    }
}

/// One tempo entry of the tab, as Songsterr's player carries it through its steps: `position` counts 960 to
/// a quarter note from the start of `measure`, `bpm` counts notes of `unit` (4 a quarter, 2 a half, 8 an eighth).
#[derive(Clone, Debug, PartialEq)]
struct Tempo {
    measure: i64,
    position: f64,
    bpm: f64,
    unit: i64,
    dotted: bool,
    linear: bool,
    /// For a fermata's slow stretch: how long it holds, in the units of `position`.
    span: f64,
}

/// Position units (960 to a quarter note) are cut to this many steps a quarter note, as the player does.
const STEPS_PER_QUARTER: f64 = 16384.0;

/// Places in a measure are sums of thirds and fifths of notes: two that differ by less than this are the same place.
const EDGE: f64 = 1e-9;

/// JavaScript's rounding: a half goes up.
fn round_half_up(x: f64) -> f64 {
    (x + 0.5).floor()
}

impl Tempo {
    fn of(v: &Value) -> Option<Tempo> {
        Some(Tempo {
            measure: v["measure"].as_i64().unwrap_or(0),
            position: v["position"].as_f64().unwrap_or(0.0),
            bpm: v["bpm"].as_f64()?,
            unit: v["type"].as_i64().unwrap_or(4),
            dotted: truthy(&v["dotted"]),
            linear: truthy(&v["linear"]),
            span: 0.0,
        })
    }

    fn plain(measure: i64, position: f64, bpm: f64, unit: i64) -> Tempo {
        Tempo {
            measure,
            position,
            bpm,
            unit,
            dotted: false,
            linear: false,
            span: 0.0,
        }
    }

    /// Quarter notes a minute, cut to a whole number.
    fn quarter_bpm(&self) -> f64 {
        let bpm = match self.unit {
            8 => self.bpm / 2.0,
            2 => self.bpm * 2.0,
            _ => self.bpm,
        };
        (if self.dotted { bpm * 1.5 } else { bpm }).floor()
    }
}

/// A measure's length in tempo position units.
fn position_length(sig: [i64; 2]) -> f64 {
    3840.0 * sig[0] as f64 / sig[1] as f64
}

fn by_place(a: &Tempo, b: &Tempo) -> std::cmp::Ordering {
    a.measure
        .cmp(&b.measure)
        .then(a.position.total_cmp(&b.position))
}

/// How long a fermata holds: the beat it stands on, or the smallest halving of the beat that it starts on.
fn fermata_span(position: f64, sig: [i64; 2]) -> f64 {
    let beat = position_length(sig) / sig[0] as f64;
    let part = (position / beat).rem_euclid(1.0);
    if part.abs() < 1e-9 {
        return beat;
    }
    for halvings in 1..=7 {
        let pieces = 2f64.powi(halvings);
        if (part * pieces - (part * pieces).round()).abs() < 1e-9 {
            return beat / pieces;
        }
    }
    beat / 128.0
}

/// The tempo list with every fermata written in as a slow stretch and a return to the tempo after it.
fn with_fermatas(tempo: Vec<Tempo>, track: &Value, sigs: &[[i64; 2]]) -> Vec<Tempo> {
    // (measure, position, length 0 to 1)
    let mut fermatas: Vec<(i64, f64, f64)> = track["automations"]["fermata"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .map(|f| {
            (
                f["measure"].as_i64().unwrap_or(0),
                f["position"].as_f64().unwrap_or(0.0),
                f["length"].as_f64().unwrap_or(0.0),
            )
        })
        .collect();
    if fermatas.is_empty() || tempo.is_empty() {
        return tempo;
    }
    fermatas.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    fn put(out: &mut Vec<Tempo>, entry: Tempo) {
        match out
            .iter_mut()
            .find(|e| e.measure == entry.measure && e.position == entry.position)
        {
            Some(same) => *same = entry,
            None => out.push(entry),
        }
    }
    let mut carried = tempo[0].clone();
    let mut out: Vec<Tempo> = Vec::new();
    for (t, &sig) in sigs.iter().enumerate() {
        let t = t as i64;
        let mut here: Vec<Tempo> = tempo.iter().filter(|e| e.measure == t).cloned().collect();
        let first_here = here.first().cloned().unwrap_or_else(|| carried.clone());
        here.sort_by(|a, b| a.position.total_cmp(&b.position));
        if t == 0 && !here.iter().any(|e| e.position == 0.0) {
            out.push(Tempo {
                measure: 0,
                position: 0.0,
                ..first_here.clone()
            });
        }
        out.extend(here.iter().cloned());
        for &(_, at, length) in fermatas.iter().filter(|f| f.0 == t) {
            let span = fermata_span(at, sig);
            let end = at + span;
            let before = here
                .iter()
                .rev()
                .find(|e| e.position <= at)
                .unwrap_or(&carried);
            let after = here
                .iter()
                .rev()
                .find(|e| e.position <= end)
                .unwrap_or(&carried);
            let slow =
                round_half_up(before.bpm * (-7.0 / 12.0 * (0.2 + length * 0.8) + 11.0 / 12.0));
            put(
                &mut out,
                Tempo {
                    span,
                    ..Tempo::plain(t, at, slow, before.unit)
                },
            );
            let back = Tempo::plain(t, end, after.bpm, after.unit);
            if end >= position_length(sig) {
                let next = t + 1;
                let taken = tempo.iter().any(|e| e.measure == next && e.position == 0.0)
                    || fermatas.iter().any(|f| f.0 == next && f.1 == 0.0);
                if (next as usize) < sigs.len() && !taken {
                    put(
                        &mut out,
                        Tempo {
                            measure: next,
                            position: 0.0,
                            ..back
                        },
                    );
                }
            } else if !out.iter().any(|e| e.measure == t && e.position == end)
                && !fermatas.iter().any(|f| f.0 == t && f.1 == end)
            {
                put(&mut out, back);
            }
        }
        carried = here.last().cloned().unwrap_or(first_here);
    }
    // in written order, without doubles and without anything that starts inside a fermata's slow stretch
    out.sort_by(by_place);
    let mut kept: Vec<Tempo> = Vec::new();
    let mut held_until: HashMap<i64, f64> = HashMap::new();
    for e in out {
        if kept
            .iter()
            .any(|k| k.measure == e.measure && k.position == e.position && k.bpm == e.bpm)
        {
            continue;
        }
        let held = held_until.get(&e.measure).copied();
        if held.is_some_and(|until| e.position > 0.0 && e.position < until) {
            continue;
        }
        if e.span > 0.0 && held.is_none_or(|until| until == 0.0 || e.position + e.span > until) {
            held_until.insert(e.measure, e.position + e.span);
        }
        kept.push(e);
    }
    kept
}

/// The tempo list with every gradual change written in as steps: one step a quarter note, 64 at most, from
/// the entry before a `linear` entry up to it.
fn with_ramps(tempo: Vec<Tempo>, sigs: &[[i64; 2]]) -> Vec<Tempo> {
    if tempo.len() < 2 || !tempo.iter().any(|e| e.linear) {
        return tempo;
    }
    let lengths: Vec<f64> = sigs.iter().map(|s| position_length(*s)).collect();
    let mut offsets = Vec::with_capacity(lengths.len());
    let mut sum = 0.0;
    for len in &lengths {
        offsets.push(sum);
        sum += len;
    }
    let spot = |e: &Tempo| {
        usize::try_from(e.measure)
            .ok()
            .and_then(|m| offsets.get(m))
            .copied()
            .unwrap_or(0.0)
            + e.position
    };
    let mut sorted = tempo.clone();
    sorted.sort_by(|a, b| spot(a).total_cmp(&spot(b)));
    let mut taken: Vec<(i64, f64)> = sorted.iter().map(|e| (e.measure, e.position)).collect();
    let mut steps: Vec<Tempo> = Vec::new();
    for pair in sorted.windows(2) {
        let (from, to) = (&pair[0], &pair[1]);
        let (slow, fast) = (from.quarter_bpm(), to.quarter_bpm());
        let (start, stretch) = (spot(from), spot(to) - spot(from));
        if !to.linear || slow == fast || stretch <= 0.0 {
            continue;
        }
        let count = round_half_up(stretch / 960.0).clamp(1.0, 64.0) as usize;
        for k in 1..count {
            let share = k as f64 / count as f64;
            let at = start + stretch * share;
            let m = (0..offsets.len())
                .find(|&m| at < offsets[m] + lengths[m])
                .unwrap_or(offsets.len().saturating_sub(1));
            let position = round_half_up(at - offsets.get(m).copied().unwrap_or(0.0))
                .clamp(0.0, (lengths.get(m).copied().unwrap_or(1.0) - 1.0).max(0.0));
            if !taken.contains(&(m as i64, position)) {
                taken.push((m as i64, position));
                steps.push(Tempo::plain(
                    m as i64,
                    position,
                    round_half_up(slow + (fast - slow) * share),
                    4,
                ));
            }
        }
    }
    if steps.is_empty() {
        return tempo;
    }
    let mut all = tempo;
    all.extend(steps);
    all.sort_by(by_place);
    all
}

/// Every tempo entry of the tab the way Songsterr's player ends up using it. The tempo lives in the track's
/// `automations`; measures count from the first entry's own measure; no entry at all means 100 bpm.
fn tempo_list(track: &Value, sigs: &[[i64; 2]]) -> Vec<Tempo> {
    let auto = &track["automations"];
    let mut read: Vec<Tempo> = auto["tempo"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .filter_map(Tempo::of)
        .collect();
    if read.is_empty() {
        read.push(Tempo::plain(0, 0.0, 100.0, 4));
    }
    let first = read[0].measure;
    let mut list: Vec<Tempo> = Vec::new();
    for mut e in read {
        e.measure -= first;
        match list
            .iter_mut()
            .find(|k| k.measure == e.measure && k.position == e.position)
        {
            Some(same) => *same = e,
            None => list.push(e),
        }
    }
    let list = with_fermatas(list, track, sigs);
    if truthy(&auto["gradualTempo"]) {
        with_ramps(list, sigs)
    } else {
        list
    }
}

/// The tempo changes of one written measure: (whole notes from its start, quarter-note bpm). Two entries on
/// one step: the first listed stands.
fn tempo_changes(list: &[Tempo], measure: usize) -> Vec<(f64, f64)> {
    let mut steps: Vec<(f64, f64)> = Vec::new();
    for e in list.iter().filter(|e| e.measure == measure as i64) {
        let step = (e.position * STEPS_PER_QUARTER / 960.0).floor();
        if e.quarter_bpm() > 0.0 && !steps.iter().any(|s| s.0 == step) {
            steps.push((step, e.quarter_bpm()));
        }
    }
    steps
        .into_iter()
        .map(|(step, bpm)| (step / (4.0 * STEPS_PER_QUARTER), bpm))
        .collect()
}

/// A swing ("triplet feel"): pairs of `unit` notes played long-short (or short-long) instead of evenly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Feel {
    /// 8 for eighth-note pairs, 16 for sixteenths.
    unit: i64,
    /// How much of its written length the first and the second note of a pair get.
    first: Frac,
    second: Frac,
    /// The plain triplet feel leaves written duplets alone.
    plain: bool,
}

/// The swing of every written measure: a measure without its own mark keeps the one before it.
fn feels(track: &Value) -> Vec<Option<Feel>> {
    let mut current = None;
    measures(track)
        .iter()
        .map(|m| {
            if let Some(name) = m["tripletFeel"].as_str().filter(|n| !n.is_empty()) {
                let unit = if name.ends_with("8th") { 8 } else { 16 };
                let kind = name
                    .split(|c: char| c.is_ascii_digit())
                    .next()
                    .unwrap_or("");
                let shares = match kind {
                    "" => Some((Frac { n: 4, d: 3 }, Frac { n: 2, d: 3 })),
                    "dotted" => Some((Frac { n: 3, d: 2 }, Frac { n: 1, d: 2 })),
                    "scottish" => Some((Frac { n: 1, d: 2 }, Frac { n: 3, d: 2 })),
                    _ => None,
                };
                current = shares
                    .filter(|_| name != "off")
                    .map(|(first, second)| Feel {
                        unit,
                        first,
                        second,
                        plain: kind.is_empty(),
                    });
            }
            current
        })
        .collect()
}

/// The sounding length of every beat of a measure under a swing, voice by voice. A pair is left even when a
/// note that starts in it does not fit the swing's grid, or when the pair runs past the end of the voice.
fn swung(measure: &Value, feel: Feel) -> Option<Vec<Vec<Frac>>> {
    let pair_of =
        |at: Frac| (i128::from(at.n) * i128::from(feel.unit)).div_euclid(i128::from(at.d) * 2);
    let plays = |v: &Value| !truthy(&v["rest"]) && !beats(v).is_empty();
    let lengths = |v: &Value| {
        beats(v)
            .iter()
            .map(|b| Frac::of(&b["duration"]))
            .collect::<Option<Vec<_>>>()
    };
    let starts = |v: &Value| {
        let mut at = Frac::ZERO;
        let places = beats(v)
            .iter()
            .map(|b| {
                let here = at;
                if !truthy(&b["graceNote"]) {
                    at = at.plus(Frac::of(&b["duration"])?)?;
                }
                Some(here)
            })
            .collect::<Option<Vec<_>>>()?;
        Some((places, at))
    };
    let mut even = Vec::new();
    for v in voices(measure).iter().filter(|v| plays(v)) {
        for (b, at) in beats(v).iter().zip(starts(v)?.0) {
            let d = Frac::of(&b["duration"])?;
            let off_grid = feel.unit % d.d != 0;
            if !truthy(&b["graceNote"])
                && (off_grid || feel.plain && b["tuplet"].as_i64() == Some(2))
            {
                even.push(pair_of(at));
            }
        }
    }
    let unit = Frac { n: 1, d: feel.unit };
    voices(measure)
        .iter()
        .map(|v| {
            let written = lengths(v)?;
            if !plays(v) {
                return Some(written);
            }
            let (places, total) = starts(v)?;
            let sounding = |at: Frac| {
                let pair = pair_of(at);
                if even.contains(&pair)
                    || total.less(Frac::new((pair + 1) * 2, i128::from(feel.unit))?)
                {
                    return Some(at);
                }
                let begin = Frac::new(pair * 2, i128::from(feel.unit))?;
                let into = at.minus(begin)?;
                if unit.less(into) {
                    begin
                        .plus(unit.times(feel.first)?)?
                        .plus(into.minus(unit)?.times(feel.second)?)
                } else {
                    begin.plus(into.times(feel.first)?)
                }
            };
            beats(v)
                .iter()
                .zip(written.iter().zip(places))
                .map(|(b, (d, at))| {
                    if truthy(&b["graceNote"]) {
                        Some(*d)
                    } else {
                        sounding(at.plus(*d)?)?.minus(sounding(at)?)
                    }
                })
                .collect()
        })
        .collect()
}

/// Where a beat sounds in its measure: its start and its length, in whole notes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Place {
    pub(super) start: f64,
    pub(super) len: f64,
}

/// The sounding length of every beat of a measure in whole notes, voice by voice: swung where the measure
/// swings, and never longer than the measure's time signature (`total`).
fn sounding_lengths(
    measure: &Value,
    total: f64,
    feel: Option<Feel>,
) -> Result<Vec<Vec<f64>>, DurationOverflow> {
    let exact: Vec<Vec<Frac>> = match feel {
        Some(feel) => swung(measure, feel),
        None => voices(measure)
            .iter()
            .map(|v| beats(v).iter().map(|b| Frac::of(&b["duration"])).collect())
            .collect(),
    }
    .ok_or(DurationOverflow)?;
    Ok(exact
        .iter()
        .map(|v| v.iter().map(|d| d.float().min(total)).collect())
        .collect())
}

/// How much time the last note of a voice before measure `idx` can lend to grace notes that open the measure.
pub(super) fn room_before(
    track: &Value,
    sigs: &[[i64; 2]],
    feels: &[Option<Feel>],
    idx: usize,
    voice: usize,
) -> Result<Option<f64>, DurationOverflow> {
    let ms = measures(track);
    (0..idx)
        .rev()
        .find_map(|k| {
            let bs = beats(voices(&ms[k]).get(voice)?);
            let last = bs.iter().rposition(|b| !truthy(&b["graceNote"]))?;
            let total = sigs[k][0] as f64 / sigs[k][1] as f64;
            Some(
                sounding_lengths(&ms[k], total, feels[k]).map(|mut lengths| {
                    let lengths = lengths.swap_remove(voice);
                    let start: f64 = (0..last)
                        .filter(|&b| !truthy(&bs[b]["graceNote"]))
                        .map(|b| lengths[b])
                        .sum();
                    if last + 1 == bs.len() && start < total - EDGE {
                        total - start
                    } else {
                        lengths[last]
                    }
                }),
            )
        })
        .transpose()
}

/// Where every beat of a measure sounds, voice by voice, the way Songsterr's player places them: beats follow
/// each other by their own lengths (after swing), grace notes take their time from a neighbour, and the last
/// beat is cut at the bar line. `total` is the measure's time signature in whole notes; `lent` tells how much
/// time the note before the measure can lend, by voice.
pub(super) fn beat_places(
    measure: &Value,
    total: f64,
    feel: Option<Feel>,
    first_measure: bool,
    lent: &dyn Fn(usize) -> Result<Option<f64>, DurationOverflow>,
) -> Result<Vec<Vec<Place>>, DurationOverflow> {
    voices(measure)
        .iter()
        .zip(sounding_lengths(measure, total, feel)?)
        .enumerate()
        .map(|(voice, (v, lengths))| {
            let bs = beats(v);
            let grace: Vec<bool> = bs.iter().map(|b| truthy(&b["graceNote"])).collect();
            let mut out: Vec<Place> = lengths
                .iter()
                .map(|len| Place {
                    start: 0.0,
                    len: *len,
                })
                .collect();
            let mut end = 0.0;
            for (place, _) in out.iter_mut().zip(&grace).filter(|(_, g)| !**g) {
                place.start = end;
                end += place.len;
            }
            // groups of grace notes: (first, one past the last, played on the beat)
            let mut groups: Vec<(usize, usize, bool)> = Vec::new();
            let mut on_beat: Vec<bool> = bs
                .iter()
                .map(|b| b["graceNote"].as_str() == Some("onBeat"))
                .collect();
            let mut i = 0;
            while i < bs.len() {
                let j = (i..bs.len()).find(|&k| !grace[k]).unwrap_or(bs.len());
                if j > i {
                    // before-the-beat grace notes on the very first beat of the tab have nothing to take time from
                    if first_measure && voice == 0 && i == 0 && !on_beat[i] {
                        on_beat[i..j].fill(true);
                    }
                    groups.push((i, j, on_beat[i]));
                }
                i = j + 1;
            }
            // a group is squeezed into half of the note it takes its time from, and into one grace note's length
            for &(i, j, on) in &groups {
                let room = match (on, i.checked_sub(1)) {
                    (true, _) if j < bs.len() => {
                        Some(if j + 1 == bs.len() && out[j].start < total - EDGE {
                            total - out[j].start
                        } else {
                            out[j].len
                        })
                    }
                    (true, _) => None,
                    (false, Some(p)) => Some(if p + 1 == bs.len() && out[p].start < total - EDGE {
                        total - out[p].start
                    } else {
                        out[p].len
                    }),
                    (false, None) => lent(voice)?,
                };
                if let Some(room) = room {
                    let dots = (i..j)
                        .map(|k| bs[k]["dots"].as_i64().unwrap_or(0))
                        .max()
                        .unwrap_or(0);
                    let share = [0.5, 0.25, 0.125][dots.clamp(0, 2) as usize];
                    let sum: f64 = out[i..j].iter().map(|g| g.len).sum();
                    let most = f64::min(room * (1.0 - share), sum / (j - i) as f64);
                    if sum > most {
                        out[i..j]
                            .iter_mut()
                            .for_each(|g| g.len = most / (j - i) as f64);
                    }
                }
            }
            // each grace note starts from the next plain note: one played on the beat pushes that note and
            // the on-beat grace notes after it later; one played before the beat moves itself and the
            // before-beat grace notes ahead of it earlier, and shortens the note before
            let mut shift = vec![0.0f64; bs.len()];
            for &(i, j, _) in &groups {
                let after = (j < bs.len()).then_some(j);
                for k in i..j {
                    let len = out[k].len;
                    out[k].start = after.map_or(total, |n| out[n].start);
                    if on_beat[k] {
                        (k + 1..j)
                            .take_while(|&n| on_beat[n])
                            .for_each(|n| shift[n] += len);
                        if let Some(n) = after {
                            out[n].len -= len;
                            shift[n] += len;
                        }
                    } else {
                        shift[k] -= len;
                        (i..k)
                            .rev()
                            .take_while(|&n| !on_beat[n])
                            .for_each(|n| shift[n] -= len);
                        if let Some(p) = i.checked_sub(1) {
                            out[p].len = (out[p].len - len).max(0.0);
                        }
                    }
                }
            }
            out.iter_mut()
                .zip(&shift)
                .for_each(|(place, by)| place.start += by);
            for (place, g) in out.iter_mut().zip(&grace) {
                if place.start + place.len > total + EDGE && (*g || place.start < total - EDGE) {
                    place.len = (total - place.start).max(0.0);
                }
            }
            Ok(out)
        })
        .collect()
}

/// The length of every written measure in whole notes: its time signature, whatever its beats add up to.
/// Only a tab marked as starting with a pickup has a first measure as long as its longest voice, less the
/// time its last note lends to grace notes that open the next measure.
fn measure_lengths(
    track: &Value,
    sigs: &[[i64; 2]],
    feels: &[Option<Feel>],
) -> Result<Vec<f64>, DurationOverflow> {
    let (ms, pickup) = (measures(track), truthy(&track["anacrusis"]));
    let total = |i: usize| sigs[i][0] as f64 / sigs[i][1] as f64;
    let is_grace = |b: &Value| truthy(&b["graceNote"]);
    (0..ms.len())
        .map(|i| {
            if !pickup || i != 0 && !truthy(&ms[i]["anacrusis"]) {
                return Ok(total(i));
            }
            let mut places = beat_places(&ms[i], total(i), feels[i], i == 0, &|_| Ok(None))?;
            for (v, voice) in places.iter_mut().enumerate() {
                let bs = beats(&voices(&ms[i])[v]);
                // the next measure where this voice plays: its opening grace notes take their time from here
                let (Some(last), Some(k)) = (
                    bs.iter().rposition(|b| !is_grace(b)),
                    (i + 1..ms.len())
                        .find(|&k| voices(&ms[k]).get(v).is_some_and(|x| !beats(x).is_empty())),
                ) else {
                    continue;
                };
                let lens = beat_places(&ms[k], total(k), feels[k], false, &|v| {
                    room_before(track, sigs, feels, k, v)
                })?
                .swap_remove(v);
                let mut left = total(i) - voice[last].start;
                for (_, grace) in beats(&voices(&ms[k])[v])
                    .iter()
                    .zip(lens)
                    .take_while(|(b, _)| is_grace(b))
                    .filter(|(b, _)| b["graceNote"].as_str() != Some("onBeat"))
                {
                    if last + 1 == bs.len() {
                        left -= grace.len;
                        voice[last].len = voice[last].len.min(left);
                    } else {
                        voice[last].len -= grace.len;
                    }
                }
            }
            Ok(places
                .iter()
                .map(|v| v.iter().map(|p| p.len).sum::<f64>())
                .fold(0.0, f64::max))
        })
        .collect()
}

/// Every played measure at the tab's own tempo. The tempo at any moment is the last change the playing has
/// passed, so a repeat that jumps back keeps the tempo it left with; before the first change it is 100 bpm.
fn walk(track: &Value, order: &[usize], sigs: &[[i64; 2]], lengths: &[f64]) -> Vec<Slot> {
    let list = tempo_list(track, sigs);
    // every change by where the playing meets it, in whole notes from the start
    let (mut changes, mut begins, mut at) = (Vec::new(), Vec::with_capacity(order.len()), 0.0f64);
    for &idx in order {
        begins.push(at);
        changes.extend(
            tempo_changes(&list, idx)
                .into_iter()
                .map(|(place, bpm)| (at + place, bpm)),
        );
        at += lengths[idx];
    }
    changes.sort_by(|a, b| a.0.total_cmp(&b.0));

    let (mut out, mut next, mut bpm) = (Vec::with_capacity(order.len()), 0usize, 100.0f64);
    for (slot, &idx) in order.iter().enumerate() {
        let (from, to) = (begins[slot], begins[slot] + lengths[idx]);
        while next < changes.len() && changes[next].0 <= from {
            bpm = changes[next].1;
            next += 1;
        }
        let (start_bpm, mut x, mut seconds, mut curve) = (bpm, from, 0.0f64, vec![(0.0, 0.0)]);
        while next < changes.len() && changes[next].0 < to {
            seconds += (changes[next].0 - x) * 240.0 / bpm;
            x = changes[next].0;
            bpm = changes[next].1;
            next += 1;
            curve.push(((x - from) / lengths[idx], seconds));
        }
        seconds += (to - x) * 240.0 / bpm;
        curve.push((1.0, seconds));
        let warp = if curve.len() == 2 || seconds <= 0.0 {
            Vec::new()
        } else {
            curve.iter().map(|(x, t)| (*x, t / seconds)).collect()
        };
        out.push(Slot {
            sig: sigs[idx],
            length: lengths[idx],
            seconds,
            bpm: start_bpm,
            warp,
        });
    }
    out
}

/// Start time of every played measure plus the end of the last one, and how many had no sync point.
///
/// Songsterr keeps one sync point per played measure. Where it keeps fewer (seen: a repeated first measure
/// under one point), a gap that is two or more measures long is shared out between them. Measures past the
/// last point run at the tab's tempo, scaled by how the synced ones ran.
pub fn slot_times(nominal: &[f64], points: &[f64]) -> (Vec<f64>, usize) {
    let n = nominal.len();
    if n == 0 {
        return (vec![0.0], 0);
    }
    if points.is_empty() {
        let (mut starts, mut t) = (Vec::with_capacity(n + 1), 0.0);
        for d in nominal {
            starts.push(t);
            t += d;
        }
        starts.push(t);
        return (starts, 0);
    }
    let mut starts: Vec<Option<f64>> = vec![None; n];
    let mut deficit = n.saturating_sub(points.len()) as i64;
    let (mut i, mut j) = (0usize, 0usize);
    let mut ratios = Vec::new();
    while i < n && j < points.len() {
        starts[i] = Some(points[j]);
        let mut k = 1usize;
        let gap = points.get(j + 1).map(|next| next - points[j]);
        if let Some(gap) = gap {
            if deficit > 0 && nominal[i] > 0.0 {
                let measures_in_gap = (gap / nominal[i]).round_ties_even() as i64;
                k = measures_in_gap.min(deficit + 1).min((n - i) as i64).max(1) as usize;
            }
            let total: f64 = nominal[i..i + k].iter().sum();
            if total > 0.0 {
                ratios.push(gap / total);
                let mut t = points[j];
                for q in 1..k {
                    t += gap * nominal[i + q - 1] / total;
                    starts[i + q] = Some(t);
                }
            }
        }
        deficit -= k as i64 - 1;
        i += k;
        j += 1;
    }
    ratios.sort_by(f64::total_cmp);
    let ratio = ratios.get(ratios.len() / 2).copied().unwrap_or(1.0);
    let unsynced = starts.iter().filter(|s| s.is_none()).count();
    let mut out: Vec<f64> = Vec::with_capacity(n + 1);
    for q in 0..n {
        let t = starts[q].unwrap_or_else(|| out[q - 1] + nominal[q - 1] * ratio);
        out.push(t);
    }
    out.push(out[n - 1] + nominal[n - 1] * ratio);
    (out, unsynced)
}
