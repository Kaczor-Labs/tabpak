use std::collections::BTreeMap;
use std::path::Path;

use qrs_audio::decode::{Pcm, decode};
use qrs_audio::stems::StemSet;
use qrs_formats::feedpak::StemInfo;
use qrs_formats::song_audio::{EncodedAudio, song_audio, song_stems};
use qrs_formats::{Keys, Package};
use serde::Deserialize;

#[derive(Debug, Deserialize, PartialEq)]
pub struct StemStats {
    pub rate: u32,
    pub channels: u16,
    pub frames: usize,
    pub first_impulse: Option<usize>,
    pub last_impulse: Option<usize>,
}

pub struct PackAudio {
    pub stems: BTreeMap<String, Pcm>,
    mix_stems: Vec<StemInfo>,
    mixdown: Option<String>,
}

impl PackAudio {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut package =
            Package::open(path, &Keys::default(), None).map_err(|error| error.to_string())?;
        let feedpak = package.feedpak().ok_or("expected a feedpak")?;
        let duration = feedpak
            .manifest
            .get("duration")
            .and_then(serde_json::Value::as_f64)
            .ok_or("missing numeric duration")?;
        let declared = feedpak.stems();
        let declared_count = feedpak
            .manifest
            .get("stems")
            .and_then(serde_json::Value::as_array)
            .ok_or("missing stem declarations")?
            .len();
        if declared.len() != declared_count || declared.is_empty() {
            return Err("invalid stem declarations".into());
        }

        let (mixer, full) = song_stems(&mut package)
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        let playable = song_audio(&mut package, false)
            .map_err(|error| error.to_string())?
            .ok_or("no playable stem")?;
        let mut stems = BTreeMap::new();
        for entry in &declared {
            let id = entry
                .get("id")
                .and_then(serde_json::Value::as_str)
                .ok_or("stem needs an id")?;
            let file = entry["file"].as_str().ok_or("stem needs a file")?;
            let audio = if mixer.is_empty() && declared.len() == 1 && playable.origin == file {
                Some(&playable)
            } else if id == "full" {
                full.as_ref().filter(|audio| audio.origin == file)
            } else {
                mixer
                    .iter()
                    .find(|stem| stem.info.id == id && stem.info.file == file)
                    .map(|stem| &stem.audio)
            }
            .ok_or_else(|| format!("{id}: player did not resolve {file}"))?;
            if stems
                .insert(id.to_owned(), decode_stem(id, audio)?)
                .is_some()
            {
                return Err(format!("{id}: duplicate stem id"));
            }
        }

        let longest = stems.values().map(Pcm::duration).fold(0.0, f64::max);
        if (duration - longest).abs() > 0.001 {
            return Err(format!(
                "duration {duration} s, longest decoded stem {longest} s"
            ));
        }
        let mixdown = if mixer.is_empty() || full.is_some() {
            let id = declared
                .iter()
                .find(|entry| entry["file"] == playable.origin)
                .and_then(|entry| entry["id"].as_str())
                .ok_or("playable stem was not declared")?;
            Some(id.to_owned())
        } else {
            None
        };
        Ok(Self {
            stems,
            mix_stems: mixer.into_iter().map(|stem| stem.info).collect(),
            mixdown,
        })
    }

    pub fn stats(&self) -> BTreeMap<String, StemStats> {
        self.stems
            .iter()
            .map(|(id, pcm)| (id.clone(), stats(pcm)))
            .collect()
    }

    pub fn check(&self, expected: &BTreeMap<String, StemStats>) -> Result<(), String> {
        let actual = self.stats();
        if actual.len() != expected.len() {
            return Err(format!(
                "expected stems {:?}, decoded {:?}",
                expected.keys(),
                actual.keys()
            ));
        }
        for (id, stats) in expected {
            let decoded = actual
                .get(id)
                .ok_or_else(|| format!("{id}: stem missing"))?;
            if decoded != stats {
                return Err(format!("{id}: expected {stats:?}, decoded {decoded:?}"));
            }
        }
        Ok(())
    }

    pub fn mix(self, rate: u32) -> StemSet {
        let mut stems = self.stems;
        let full = self.mixdown.and_then(|id| stems.remove(&id));
        let parts = self.mix_stems.into_iter().map(|info| {
            let pcm = stems.remove(&info.id).unwrap();
            (info, pcm)
        });
        StemSet::from_pcm(rate, parts.collect(), full).unwrap()
    }
}

fn decode_stem(id: &str, audio: &EncodedAudio) -> Result<Pcm, String> {
    let pcm = decode(audio).map_err(|error| format!("{id}: {error}"))?;
    if pcm.frames() == 0 {
        return Err(format!("{id}: no decoded frames"));
    }
    Ok(pcm)
}

fn stats(pcm: &Pcm) -> StemStats {
    let mut impulses = Vec::new();
    let mut peak = 0.0;
    for (frame, samples) in pcm
        .samples
        .chunks_exact(usize::from(pcm.channels))
        .enumerate()
    {
        let amplitude = samples
            .iter()
            .map(|sample| sample.abs())
            .fold(0.0, f32::max);
        if amplitude < 0.1 {
            continue;
        }
        // Keep the strongest sample in each impulse, ignoring nearby codec ringing.
        if impulses.last().is_none_or(|last| frame - last > 4096) {
            impulses.push(frame);
            peak = amplitude;
        } else if amplitude > peak {
            *impulses.last_mut().unwrap() = frame;
            peak = amplitude;
        }
    }
    StemStats {
        rate: pcm.rate,
        channels: pcm.channels,
        frames: pcm.frames(),
        first_impulse: impulses.first().copied(),
        last_impulse: impulses.last().copied(),
    }
}
