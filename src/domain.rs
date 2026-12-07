//! What tabpak knows about a song, with no I/O: instruments and their tunings, checked inputs, and a tab's
//! tracks as Songsterr writes them.

use serde_json::Value;

use crate::error::Error;

/// The highest fret a chart uses.
pub const MAX_FRET: i64 = 24;
const MAX_SIGNATURE_COMPONENT: i64 = 64;
const MAX_DURATION_COMPONENT: i64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bass,
    Guitar,
}

impl Kind {
    /// The kind of a General MIDI program: 24 to 31 are guitars, 32 to 39 basses.
    pub fn of_program(program: i64) -> Option<Kind> {
        match program {
            24..32 => Some(Kind::Guitar),
            32..40 => Some(Kind::Bass),
            _ => None,
        }
    }

    /// The kind of a Songsterr track that sounds and is played on a guitar or a bass.
    pub fn of_track(track: &Value) -> Option<Kind> {
        let flag = |key: &str| track[key].as_bool().unwrap_or(false);
        if flag("isVocalTrack") || flag("isEmpty") {
            return None;
        }
        Kind::of_program(track["instrumentId"].as_i64().unwrap_or(-1))
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Bass => "bass",
            Kind::Guitar => "guitar",
        }
    }

    /// The open strings of standard tuning as MIDI notes, lowest first: E2 A2 D3 G3 B3 E4 on a guitar. A
    /// seventh and eighth string are measured against the top string.
    pub fn open_strings(self) -> [i64; 8] {
        match self {
            Kind::Bass => [28, 33, 38, 43, 47, 52, 52, 52],
            Kind::Guitar => [40, 45, 50, 55, 59, 64, 64, 64],
        }
    }
}

/// A YouTube video ID: 11 letters, digits, `-` or `_`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VideoId(String);

impl VideoId {
    pub fn parse(id: &str) -> Result<VideoId, Error> {
        if id.len() == 11
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            Ok(VideoId(id.to_string()))
        } else {
            Err(Error::new(
                "That isn't a YouTube video ID.",
                "Use the 11 characters after v= in the video's link.",
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for VideoId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A YouTube video Songsterr has synced to the tab: one time per played measure.
#[derive(Clone, Debug, PartialEq)]
pub struct Video {
    pub id: VideoId,
    /// None for the song's main video; "alternative", "backing", "playthrough" and the like otherwise.
    pub feature: Option<String>,
    pub points: Vec<f64>,
}

/// A length in minutes and seconds, like 3:07.
pub fn clock(seconds: f64) -> String {
    format!("{}:{:02}", seconds as u64 / 60, seconds as u64 % 60)
}

/// How far to move every note later, in seconds (negative: earlier). Always a finite number.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Offset(f64);

impl Offset {
    pub const ZERO: Offset = Offset(0.0);

    pub fn from_seconds(seconds: f64) -> Option<Offset> {
        seconds.is_finite().then_some(Offset(seconds))
    }

    pub fn seconds(self) -> f64 {
        self.0
    }

    /// Seconds as typed in a terminal, like `-0.03`.
    pub fn parse_seconds(text: &str) -> Option<Offset> {
        text.parse().ok().and_then(Offset::from_seconds)
    }

    /// Milliseconds as typed in the window, like `-30` or `-30,5`. A comma counts as the decimal point, but
    /// not one followed by exactly three digits, which reads as a thousands separator.
    pub fn parse_ms(text: &str) -> Option<Offset> {
        let text = text.trim();
        let thousands = text.split_once(',').is_some_and(|(_, fraction)| {
            fraction.bytes().take_while(u8::is_ascii_digit).count() == 3
        });
        if thousands {
            return None;
        }
        let ms: f64 = text.replacen(',', ".", 1).parse().ok()?;
        Offset::from_seconds(ms / 1000.0)
    }
}

/// One guitar or bass track, checked once: its tuning and capo read, its measures kept as Songsterr writes
/// them.
#[derive(Clone, Debug)]
pub struct TabTrack {
    pub kind: Kind,
    /// The open strings as MIDI notes, highest first as Songsterr lists them.
    pub tuning: Vec<i64>,
    /// 0 to 24.
    pub capo: i64,
    raw: Value,
}

impl TabTrack {
    /// Check a track: 4 to 8 strings of MIDI notes, a string count that matches them, time signatures and beat
    /// durations in range, tempo measures that count, and a whole-number capo. The error tells what is wrong
    /// and reads after "Track 3 ".
    pub fn new(kind: Kind, raw: Value) -> Result<TabTrack, String> {
        let tuning = tuning_of(&raw).ok_or("needs a tuning for 4 to 8 strings.")?;
        if let Some(declared) = raw.get("strings")
            && declared.as_u64() != Some(tuning.len() as u64)
        {
            return Err("has a string count that doesn't match its tuning.".into());
        }
        check_numbers(&raw)?;
        let capo = match raw.get("capo").filter(|value| !value.is_null()) {
            None => 0,
            Some(capo) => capo
                .as_i64()
                .map(|value| value.clamp(0, MAX_FRET))
                .or_else(|| capo.as_u64().map(|_| MAX_FRET))
                .ok_or("needs an integer capo.")?,
        };
        Ok(TabTrack {
            kind,
            tuning,
            capo,
            raw,
        })
    }

    pub fn strings(&self) -> usize {
        self.tuning.len()
    }

    /// The track as Songsterr writes it: measures, automations, pickup.
    pub(crate) fn raw(&self) -> &Value {
        &self.raw
    }
}

/// Whether a track lists a tuning tabpak can chart: 4 to 8 strings of MIDI notes.
pub fn has_chartable_tuning(track: &Value) -> bool {
    tuning_of(track).is_some()
}

fn tuning_of(track: &Value) -> Option<Vec<i64>> {
    let notes = track["tuning"]
        .as_array()
        .filter(|notes| (4..=8).contains(&notes.len()))?;
    notes
        .iter()
        .map(|note| note.as_u64().filter(|n| *n <= 127).map(|n| n as i64))
        .collect()
}

fn valid_number_pair(pair: &Value, max: i64) -> bool {
    (0..2).all(|i| pair[i].as_i64().is_some_and(|n| (1..=max).contains(&n)))
}

fn check_numbers(raw: &Value) -> Result<(), String> {
    for (index, measure) in measures(raw).iter().enumerate() {
        let signature = &measure["signature"];
        if !signature.is_null() && !valid_number_pair(signature, MAX_SIGNATURE_COMPONENT) {
            return Err(format!(
                "has an invalid time signature in measure {}. Use integers from 1 to {MAX_SIGNATURE_COMPONENT}.",
                index + 1
            ));
        }
        for beat in voices(measure).iter().flat_map(beats) {
            let duration = &beat["duration"];
            if !duration.is_null() && !valid_number_pair(duration, MAX_DURATION_COMPONENT) {
                return Err(format!(
                    "has an invalid beat duration in measure {}. Use integers from 1 to {MAX_DURATION_COMPONENT}.",
                    index + 1
                ));
            }
        }
    }

    // a tempo entry counts when it has a bpm; its measure counts from the first entry's
    let mut first = None;
    for entry in raw["automations"]["tempo"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["bpm"].as_f64().is_some())
    {
        let raw_measure = &entry["measure"];
        let measure = raw_measure.as_i64().unwrap_or(0);
        if !raw_measure.is_null() && raw_measure.as_i64().is_none()
            || measure.checked_sub(*first.get_or_insert(measure)).is_none()
        {
            return Err("has a tempo measure outside the supported range.".into());
        }
    }
    Ok(())
}

/// Python's truth of a JSON value: null, false, 0, "" and empty containers are false.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|x| x != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub(crate) fn beats(voice: &Value) -> &[Value] {
    voice["beats"].as_array().map(Vec::as_slice).unwrap_or(&[])
}

pub(crate) fn voices(measure: &Value) -> &[Value] {
    measure["voices"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

pub(crate) fn measures(track: &Value) -> &[Value] {
    track["measures"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_id_is_eleven_url_safe_ascii_characters() {
        for id in ["abcXYZ01234", "-_-_-_-_-_-", "a1B2c3D4e5F"] {
            assert_eq!(
                VideoId::parse(id).map(|v| v.to_string()),
                Ok(id.to_string())
            );
        }
        for id in [
            "",
            "abcXYZ0123",
            "abcXYZ012345",
            "abc/XYZ0123",
            "../../../..",
            "..abcXYZ012",
            "%(ext)s0123",
            "abc%2FXYZ01",
            "abc&XYZ0123",
            "abc?XYZ0123",
            "abc XYZ0123",
            "abcXYZ0123\n",
            "\tabcXYZ0123",
            "ąbcXYZ0123",
            "ąbcXYZ01234",
        ] {
            assert!(VideoId::parse(id).is_err(), "{id:?}");
        }
        assert_eq!(
            VideoId::parse("abc/XYZ0123").unwrap_err().to_string(),
            "That isn't a YouTube video ID. Use the 11 characters after v= in the video's link."
        );
    }
}
