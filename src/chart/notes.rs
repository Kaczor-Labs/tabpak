//! Played notes to the chart quickRS reads: notes and chords with their techniques, where the fretting hand
//! sits, and chord shapes.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::frac::Frac;
use super::timing::{TimingGrid, beat_places, room_before};
use super::{DurationOverflow, round_to, round3, tuning_offsets};
use crate::domain::{MAX_FRET, TabTrack, beats, measures, truthy, voices};

/// Notes this long (of a whole note) or longer get a sustain tail.
const SUSTAIN_FROM: Frac = Frac { n: 3, d: 16 };

/// One track's chart.
#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub name: String,
    /// Semitones from standard tuning, lowest string first.
    pub tuning: Vec<i64>,
    pub capo: i64,
    /// Notes struck on their own.
    pub notes: Vec<Note>,
    pub chords: Vec<Chord>,
    pub anchors: Vec<Anchor>,
    pub handshapes: Vec<Handshape>,
    pub templates: Vec<Template>,
}

/// A struck or tied note.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    /// Seconds, to the millisecond.
    pub t: f64,
    /// 0 is the lowest string.
    pub string: i64,
    pub fret: i64,
    pub slide: Option<Slide>,
    /// Sounded from the note before on its string without picking.
    pub legato: Option<Legato>,
    /// How long it rings on, in seconds.
    pub sustain: Option<f64>,
    pub bend: Option<Bend>,
    pub marks: Marks,
    pub harmonic: Option<Harmonic>,
    pub pick: Option<Pick>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slide {
    /// Into the next note's fret; `legato` when that note isn't picked again.
    To { fret: i64, legato: bool },
    /// Off the note to this fret, with no note to land on.
    Unpitched(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Legato {
    HammerOn,
    PullOff,
}

/// A bend: its peak in semitones, its intent (2 a prebend, 3 a prebend released, 4 a bend released, else 0)
/// and its curve of (seconds into the note, semitones).
#[derive(Clone, Debug, PartialEq)]
pub struct Bend {
    pub peak: f64,
    pub intent: i64,
    pub curve: Vec<(f64, f64)>,
}

/// Techniques marked on a note or its beat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    pub muted: bool,
    pub palm_mute: bool,
    pub accent: bool,
    pub vibrato: bool,
    pub tremolo: bool,
    pub tap: bool,
    pub slap: bool,
    pub pop: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harmonic {
    /// A natural or tapped harmonic.
    Natural,
    /// Any other harmonic.
    Pinch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Down,
    Up,
}

/// Notes struck together on two or more strings.
#[derive(Clone, Debug, PartialEq)]
pub struct Chord {
    pub t: f64,
    /// Its shape in the chart's templates.
    pub template: usize,
    pub notes: Vec<Note>,
    /// The shape before it again, right after it: the hand stays put.
    pub repeat: bool,
}

/// From `time` on, the fretting hand covers `width` frets from `fret`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub time: f64,
    pub fret: i64,
    pub width: i64,
}

/// How long a chord shape is held.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Handshape {
    pub chord_id: usize,
    pub start_time: f64,
    pub end_time: f64,
}

/// A chord shape: its name and the fret on every string, lowest first, -1 where a string isn't played.
#[derive(Clone, Debug, PartialEq)]
pub struct Template {
    pub name: String,
    pub frets: Vec<i64>,
}

/// What a tied note hands to the note it lengthens.
#[derive(Default)]
struct Carry<'a> {
    slide: Option<&'a str>,
    hp: bool,
    vibrato: bool,
    let_ring: bool,
}

struct RawNote<'a> {
    t: f64,
    dur: f64,
    len: Frac,
    s: i64,
    f: i64,
    slot: usize,
    beat: &'a Value,
    note: &'a Value,
    bends: Vec<(f64, f64, &'a Value)>,
    tied: bool,
    carry: Carry<'a>,
}

/// Every struck or tied note with its time, length and the Songsterr beat and note it came from.
fn raw_notes<'a>(
    track: &'a TabTrack,
    grid: &TimingGrid,
    starts: &[f64],
) -> Result<Vec<RawNote<'a>>, DurationOverflow> {
    let raw = track.raw();
    let ms = measures(raw);
    let strings = track.strings() as i64;
    let (slots, sigs, feels) = (&grid.slots, &grid.sigs, &grid.feels);
    let mut notes = Vec::new();
    for (slot, &idx) in grid.order.iter().enumerate() {
        let m = &ms[idx];
        // a place in whole notes from the measure's start, as a time. A grace note before the bar line sits in
        // the measure before, a beat past the end of an over-full measure in the one after, at their tempo.
        let time = |place: f64| {
            let (mut k, mut place) = (slot, place);
            while place < 0.0 && k > 0 {
                k -= 1;
                place += slots[k].length;
            }
            while place >= slots[k].length && k + 1 < slots.len() {
                place -= slots[k].length;
                k += 1;
            }
            let length = slots[k].length;
            // nothing sounds before the tab starts
            starts[k]
                + (starts[k + 1] - starts[k])
                    * if length > 0.0 {
                        slots[k].time_at(place.max(0.0) / length)
                    } else {
                        0.0
                    }
        };
        let places = beat_places(
            m,
            sigs[idx][0] as f64 / sigs[idx][1] as f64,
            feels[idx],
            idx == 0,
            &|voice| room_before(raw, sigs, feels, idx, voice),
        )?;
        for (voice, places) in voices(m).iter().zip(places) {
            for (beat, place) in beats(voice).iter().zip(places) {
                let t = time(place.start);
                let dur = time(place.start + place.len) - t;
                let len = if truthy(&beat["graceNote"]) {
                    Frac { n: 1, d: 64 }
                } else {
                    Frac::of(&beat["duration"]).ok_or(DurationOverflow)?
                };
                for n in beat["notes"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    let (Some(s), Some(f)) = (n["string"].as_i64(), n["fret"].as_i64()) else {
                        continue;
                    };
                    if truthy(&n["rest"]) || !(0..strings).contains(&s) {
                        continue;
                    }
                    notes.push(RawNote {
                        t,
                        dur,
                        len,
                        s: strings - 1 - s,
                        f: f.min(MAX_FRET).saturating_add(track.capo).max(0),
                        slot,
                        beat,
                        note: n,
                        bends: if truthy(&n["bend"]) {
                            vec![(t, dur, &n["bend"])]
                        } else {
                            Vec::new()
                        },
                        tied: false,
                        carry: Carry::default(),
                    });
                }
            }
        }
    }
    notes.sort_by(|a, b| a.t.total_cmp(&b.t).then(a.s.cmp(&b.s)));
    Ok(notes)
}

/// A tied note lengthens the note before it on its string and passes on what it carries.
fn merge_ties(notes: Vec<RawNote>) -> Result<Vec<RawNote>, DurationOverflow> {
    let mut last: HashMap<i64, usize> = HashMap::new();
    let mut out: Vec<RawNote> = Vec::with_capacity(notes.len());
    for n in notes {
        if truthy(&n.note["tie"])
            && let Some(&p) = last.get(&n.s)
        {
            let prev = &mut out[p];
            prev.dur = n.t + n.dur - prev.t;
            prev.len = prev.len.plus(n.len).ok_or(DurationOverflow)?;
            prev.tied = true;
            prev.bends.extend(n.bends);
            if let Some(slide) = n.note["slide"].as_str().filter(|s| !s.is_empty()) {
                prev.carry.slide = Some(slide);
            }
            prev.carry.hp |= truthy(&n.note["hp"]);
            prev.carry.vibrato |= truthy(&n.note["leftHandVibrato"]);
            prev.carry.let_ring |= truthy(&n.beat["letRing"]);
            continue;
        }
        last.insert(n.s, out.len());
        out.push(n);
    }
    Ok(out)
}

/// The bend from Guitar Pro bend points (tone 100 = a whole step), when the note has one.
fn bend_of(n: &RawNote) -> Option<Bend> {
    let mut curve: Vec<(f64, f64)> = Vec::new();
    for (start, dur, bend) in &n.bends {
        for p in bend["points"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            let at = start - n.t + dur * p["position"].as_f64().unwrap_or(0.0) / 60.0;
            let v = round_to(p["tone"].as_f64().unwrap_or(0.0) / 50.0, 2);
            curve.push((round3(at.max(0.0)), v));
        }
    }
    if curve.is_empty() {
        return None;
    }
    curve.sort_by(|a, b| a.0.total_cmp(&b.0));
    let peak = curve.iter().map(|p| p.1).fold(f64::MIN, f64::max);
    let (first, last) = (curve[0].1, curve[curve.len() - 1].1);
    let intent = if first > 0.0 {
        if last < first { 3 } else { 2 }
    } else if last == 0.0 && peak > 0.0 {
        4
    } else {
        0
    };
    (peak > 0.0).then_some(Bend {
        peak,
        intent,
        curve,
    })
}

/// Songsterr's marks to chart notes, one per note in the same order.
fn chart_notes(notes: &[RawNote]) -> Vec<Note> {
    let mut last_on_string: HashMap<i64, usize> = HashMap::new();
    let mut following: Vec<Option<usize>> = vec![None; notes.len()];
    for (i, n) in notes.iter().enumerate() {
        if let Some(prev) = last_on_string.insert(n.s, i) {
            following[prev] = Some(i);
        }
    }
    let mut legato: HashMap<usize, Legato> = HashMap::new(); // set by the note before, on the same string
    let mut out = Vec::with_capacity(notes.len());
    for (i, n) in notes.iter().enumerate() {
        let (src, beat) = (n.note, n.beat);
        let nxt = following[i].map(|k| &notes[k]);
        let room = nxt.map(|x| x.t - n.t).unwrap_or(n.dur);
        let dead = truthy(&src["dead"]);
        let slide = n.carry.slide.or(src["slide"].as_str()).unwrap_or("");
        let vibrato = n.carry.vibrato
            || truthy(&src["leftHandVibrato"])
            || truthy(&beat["vibratoWithTremoloBar"]);
        let let_ring = n.carry.let_ring || truthy(&beat["letRing"]);
        let tremolo = truthy(&beat["tremolo"]);
        let bend = bend_of(n);

        let held = !n.len.less(SUSTAIN_FROM)
            || n.tied
            || vibrato
            || let_ring
            || bend.is_some()
            || tremolo
            || matches!(slide, "legato" | "shift" | "downwards" | "upwards");
        let mut sus = 0.0;
        if held && !dead && !truthy(&src["staccato"]) {
            sus = n.dur - f64::min(0.06, n.dur * 0.15);
            if !let_ring {
                sus = f64::min(sus, f64::max(0.0, room - 0.02));
            }
        }

        let slide = match (slide, nxt) {
            ("legato" | "shift", Some(x)) if x.f != n.f && n.f > 0 && x.f > 0 => {
                sus = room.max(0.0);
                Some(Slide::To {
                    fret: x.f,
                    legato: slide == "legato",
                })
            }
            ("downwards", _) if n.f > 1 => Some(Slide::Unpitched((n.f - 4).max(1))),
            ("upwards", _) if n.f > 0 => Some(Slide::Unpitched((n.f + 4).min(MAX_FRET))),
            _ => None,
        };

        if (n.carry.hp || truthy(&src["hp"]))
            && let Some(k) = following[i]
            && notes[k].f != n.f
        {
            let mark = if notes[k].f > n.f {
                Legato::HammerOn
            } else {
                Legato::PullOff
            };
            legato.insert(k, mark);
        }

        out.push(Note {
            t: round3(n.t),
            string: n.s,
            fret: n.f,
            slide,
            legato: legato.get(&i).copied(),
            sustain: (sus > 0.0).then(|| round3(sus)),
            bend,
            marks: Marks {
                muted: dead,
                palm_mute: truthy(&beat["palmMute"]),
                accent: truthy(&src["accentuated"]),
                vibrato,
                tremolo,
                tap: truthy(&beat["tapping"]),
                slap: truthy(&beat["slapping"]),
                pop: truthy(&beat["popping"]),
            },
            harmonic: match src["harmonic"].as_str() {
                Some("natural" | "tapped") => Some(Harmonic::Natural),
                Some(h) if !h.is_empty() => Some(Harmonic::Pinch),
                _ => None,
            },
            pick: match beat["pickStroke"].as_str() {
                Some("down") => Some(Pick::Down),
                Some("up") => Some(Pick::Up),
                _ => None,
            },
        });
    }
    out
}

/// A note's time with the lowest and highest fret it touches.
type FretSpan = (f64, i64, i64);

/// Where the fretting hand sits: a four-fret box that moves only when a note falls outside it.
fn anchors_for(notes: &[RawNote], charted: &[Note], starts: &[f64]) -> Vec<Anchor> {
    let mut per_slot: Vec<(usize, Vec<FretSpan>)> = Vec::new();
    let mut slot_index: HashMap<usize, usize> = HashMap::new();
    for (n, c) in notes.iter().zip(charted) {
        let slid = match c.slide {
            Some(Slide::To { fret, .. } | Slide::Unpitched(fret)) => fret,
            None => 0,
        };
        let frets: Vec<i64> = [c.fret, slid].into_iter().filter(|x| *x > 0).collect();
        if let (Some(lo), Some(hi)) = (frets.iter().min(), frets.iter().max()) {
            let at = *slot_index.entry(n.slot).or_insert_with(|| {
                per_slot.push((n.slot, Vec::new()));
                per_slot.len() - 1
            });
            per_slot[at].1.push((c.t, *lo, *hi));
        }
    }
    per_slot.sort_by_key(|(slot, _)| *slot);
    let mut anchors: Vec<(f64, i64, i64)> = Vec::new();
    let mut hand: Option<(i64, i64)> = None; // (fret, width)
    let inside = |hand: Option<(i64, i64)>, lo: i64, hi: i64| {
        hand.is_some_and(|(fret, width)| fret <= lo && hi < fret + width)
    };
    for (slot, events) in &per_slot {
        let lo = events.iter().map(|e| e.1).min().unwrap_or(1);
        let hi = events.iter().map(|e| e.2).max().unwrap_or(1);
        if inside(hand, lo, hi) {
            continue;
        }
        if hi - lo <= 3 {
            hand = Some((lo, 4));
            let t = if anchors.is_empty() {
                0.0
            } else {
                starts[*slot]
            };
            anchors.push((round3(t), lo, 4));
            continue;
        }
        for &(t, elo, ehi) in events {
            // the measure spans more than one box: move note by note
            if inside(hand, elo, ehi) {
                continue;
            }
            let width = (ehi - elo + 1).max(4);
            hand = Some((elo, width));
            anchors.push((round3(if anchors.is_empty() { 0.0 } else { t }), elo, width));
        }
    }
    if anchors.is_empty() {
        anchors.push((0.0, 1, 4));
    }
    // two moves at one instant: the last one stands
    let mut latest: Vec<(f64, i64, i64)> = Vec::new();
    for a in anchors {
        match latest.iter_mut().find(|x| x.0 == a.0) {
            Some(same) => *same = a,
            None => latest.push(a),
        }
    }
    latest.sort_by(|a, b| a.0.total_cmp(&b.0));
    latest
        .into_iter()
        .map(|(time, fret, width)| Anchor { time, fret, width })
        .collect()
}

impl Chart {
    /// The chart of one track, its measures starting at `starts` (one more than the played measures: the
    /// last is where the song ends).
    pub fn build(
        track: &TabTrack,
        grid: &TimingGrid,
        starts: &[f64],
        name: &str,
    ) -> Result<Chart, DurationOverflow> {
        let strings = track.strings();
        let notes = merge_ties(raw_notes(track, grid, starts)?)?;
        let charted = chart_notes(&notes);

        let (mut singles, mut chords, mut templates, mut shapes) = (
            Vec::new(),
            Vec::new(),
            Vec::<Template>::new(),
            Vec::<Handshape>::new(),
        );
        let mut template_ids: HashMap<(Vec<i64>, String), usize> = HashMap::new();
        let mut prev_chord: Option<(usize, f64)> = None; // (template, end time) when the event before was a chord
        let mut i = 0;
        while i < charted.len() {
            let t = charted[i].t;
            let mut j = i + 1;
            while j < charted.len() && charted[j].t == t {
                j += 1;
            }
            let group = i..j;
            i = j;
            let mut used: Vec<i64> = charted[group.clone()].iter().map(|n| n.string).collect();
            used.sort_unstable();
            used.dedup();
            if used.len() < 2 {
                singles.push(charted[group.start].clone());
                prev_chord = None;
                continue;
            }
            let mut frets = vec![-1i64; strings];
            for n in &charted[group.clone()] {
                if let Some(slot) = frets.get_mut(n.string as usize) {
                    *slot = n.fret;
                }
            }
            let label = notes[group.start].beat["chord"]["text"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_string();
            let next_id = templates.len();
            let template = *template_ids
                .entry((frets.clone(), label.clone()))
                .or_insert_with(|| {
                    templates.push(Template { name: label, frets });
                    next_id
                });
            let end = t + notes[group.clone()]
                .iter()
                .map(|n| n.dur)
                .fold(0.0, f64::max);
            let repeat =
                prev_chord.is_some_and(|(id, prev_end)| id == template && t - prev_end < 0.05);
            if repeat {
                if let Some(shape) = shapes.last_mut() {
                    shape.end_time = round3(end);
                }
            } else {
                shapes.push(Handshape {
                    chord_id: template,
                    start_time: t,
                    end_time: round3(end),
                });
            }
            chords.push(Chord {
                t,
                template,
                notes: charted[group].to_vec(),
                repeat,
            });
            prev_chord = Some((template, end));
        }

        Ok(Chart {
            name: name.to_string(),
            tuning: tuning_offsets(track),
            capo: track.capo,
            anchors: anchors_for(&notes, &charted, starts),
            notes: singles,
            chords,
            handshapes: shapes,
            templates,
        })
    }

    /// Notes and chords.
    pub fn count(&self) -> usize {
        self.notes.len() + self.chords.len()
    }

    /// The time of every note and chord, in order.
    pub fn event_times(&self) -> Vec<f64> {
        let mut times: Vec<f64> = self.notes.iter().map(|n| n.t).collect();
        times.extend(self.chords.iter().map(|c| c.t));
        times.sort_by(f64::total_cmp);
        times
    }

    /// The chart in feedpak's arrangement format.
    pub fn to_json(&self) -> Value {
        let fingers = |template: &Template| vec![-1; template.frets.len()];
        json!({
            "name": self.name,
            "tuning": self.tuning,
            "capo": self.capo,
            "notes": self.notes.iter().map(|n| Value::Object(n.fields(true))).collect::<Vec<_>>(),
            "chords": self.chords.iter().map(|c| {
                let mut chord = Map::new();
                chord.insert("t".into(), json!(c.t));
                chord.insert("id".into(), json!(c.template));
                chord.insert("notes".into(), c.notes.iter().map(|n| Value::Object(n.fields(false))).collect());
                if c.repeat {
                    chord.insert("hd".into(), json!(true));
                }
                Value::Object(chord)
            }).collect::<Vec<_>>(),
            "anchors": self.anchors.iter().map(|a| json!({"time": a.time, "fret": a.fret, "width": a.width})).collect::<Vec<_>>(),
            "handshapes": self.handshapes.iter().map(|h| json!({"chord_id": h.chord_id, "start_time": h.start_time, "end_time": h.end_time})).collect::<Vec<_>>(),
            "templates": self.templates.iter().map(|t| json!({"name": t.name, "displayName": t.name, "frets": t.frets, "fingers": fingers(t)})).collect::<Vec<_>>(),
        })
    }
}

impl Note {
    /// The note's feedpak fields, in feedpak's order; a chord's notes go without their time.
    fn fields(&self, with_time: bool) -> Map<String, Value> {
        let mut f = Map::new();
        if with_time {
            f.insert("t".into(), json!(self.t));
        }
        f.insert("s".into(), json!(self.string));
        f.insert("f".into(), json!(self.fret));
        match self.slide {
            Some(Slide::To { fret, legato }) => {
                f.insert("sl".into(), json!(fret));
                if legato {
                    f.insert("ln".into(), json!(true));
                }
            }
            Some(Slide::Unpitched(fret)) => {
                f.insert("slu".into(), json!(fret));
            }
            None => {}
        }
        match self.legato {
            Some(Legato::HammerOn) => f.insert("ho".into(), json!(true)),
            Some(Legato::PullOff) => f.insert("po".into(), json!(true)),
            None => None,
        };
        if let Some(sus) = self.sustain {
            f.insert("sus".into(), json!(sus));
        }
        if let Some(bend) = &self.bend {
            f.insert("bn".into(), json!(bend.peak));
            if bend.intent != 0 {
                f.insert("bt".into(), json!(bend.intent));
            }
            let curve = bend.curve.iter().map(|(t, v)| json!({"t": t, "v": v}));
            f.insert("bnv".into(), curve.collect());
        }
        let m = self.marks;
        let marks = [
            ("fhm", m.muted),
            ("pm", m.palm_mute),
            ("ac", m.accent),
            ("vb", m.vibrato),
            ("tr", m.tremolo),
            ("tp", m.tap),
            ("slp", m.slap),
            ("plk", m.pop),
        ];
        for (key, on) in marks {
            if on {
                f.insert(key.into(), json!(true));
            }
        }
        match self.harmonic {
            Some(Harmonic::Natural) => f.insert("hm".into(), json!(true)),
            Some(Harmonic::Pinch) => f.insert("hp".into(), json!(true)),
            None => None,
        };
        match self.pick {
            Some(Pick::Down) => f.insert("pkd".into(), json!(0)),
            Some(Pick::Up) => f.insert("pkd".into(), json!(1)),
            None => None,
        };
        f
    }
}
