use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde_json::Value;

use crate::chart;
use crate::songsterr;

const MAX_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) struct Score {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub transcriber: String,
    pub tracks: Vec<Track>,
    pub sync: Option<Vec<f64>>,
}

pub(crate) struct Track {
    pub id: usize,
    pub name: String,
    pub data: Value,
}

pub(crate) fn has_fretted_instrument(track: &Value) -> bool {
    let program = track["instrumentId"].as_i64().unwrap_or(-1);
    !track["isVocalTrack"].as_bool().unwrap_or(false)
        && !track["isEmpty"].as_bool().unwrap_or(false)
        && (songsterr::is_bass_program(program) || songsterr::is_guitar_program(program))
}

fn required_text(value: &Value, key: &str) -> Result<String, String> {
    value[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("The score needs a text value for {key}."))
}

impl Score {
    pub fn read(path: &Path) -> Result<Self, String> {
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|e| {
                format!("That score file didn't open ({e}). Check the path and try again.")
            })?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err("The score file is larger than 64 MiB. Use a smaller score.".into());
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| {
            format!("That score file has invalid JSON ({e}). Check the file and try again.")
        })?;
        if value["tabpak_score"].as_u64() != Some(1) {
            return Err(
                "This score version isn't supported. Use a score with tabpak_score set to 1."
                    .into(),
            );
        }
        if value["timing"].as_str() != Some("songsterr") {
            return Err(
                "This score's timing isn't supported. Use a score with songsterr timing.".into(),
            );
        }
        if value["provenance"]["source"].as_str() != Some("file") {
            return Err("This score needs file provenance. Set provenance.source to file.".into());
        }

        Self::from_file(value).map_err(|e| format!("{e} Check the score file and try again."))
    }

    fn from_file(mut value: Value) -> Result<Self, String> {
        let id = required_text(&value, "id")?;
        if id.trim().is_empty() {
            return Err("The score id is empty.".into());
        }
        let tracks = value["tracks"]
            .as_array_mut()
            .ok_or("The score needs a list of tracks.")?;
        let mut ids = HashSet::new();
        let mut fretted = Vec::new();
        for track in tracks {
            let id = track["id"]
                .as_u64()
                .and_then(|id| usize::try_from(id).ok())
                .ok_or("Every track needs a nonnegative integer id.")?;
            if !ids.insert(id) {
                return Err(format!("Track id {id} appears more than once."));
            }
            let name = required_text(track, "name")?;
            let mut data = track["data"].take();
            if !data.is_object() {
                return Err(format!("Track {id} needs a data object."));
            }
            if !has_fretted_instrument(&data) {
                continue;
            }
            let tuning = data["tuning"].as_array().filter(|tuning| {
                tuning
                    .iter()
                    .all(|note| note.as_u64().is_some_and(|n| n <= 127))
            });
            let strings = tuning
                .map(Vec::len)
                .filter(|count| (4..=8).contains(count))
                .ok_or_else(|| format!("Track {id} needs a tuning for 4 to 8 strings."))?;
            if let Some(declared) = data.get("strings")
                && declared.as_u64() != Some(strings as u64)
            {
                return Err(format!(
                    "Track {id} has a string count that doesn't match its tuning."
                ));
            }
            data["strings"] = Value::from(strings);
            chart::validate_score_numbers(&mut data)
                .map_err(|error| format!("Track {id} {error}"))?;
            fretted.push(Track { id, name, data });
        }
        let sync = value
            .get("sync")
            .map(|points| {
                points
                    .as_array()
                    .ok_or("Sync needs a list of times.")?
                    .iter()
                    .map(|point| {
                        point
                            .as_f64()
                            .filter(|time| time.is_finite())
                            .ok_or("Every sync time must be a finite number.")
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        Ok(Self {
            id,
            title: required_text(&value, "title")?,
            artist: required_text(&value, "artist")?,
            transcriber: required_text(&value, "transcriber")?,
            tracks: fretted,
            sync,
        })
    }
}
