//! A song to convert: its guitar and bass parts with their charts, its timing, and where its tab comes from.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::chart::{self, Chart, TimingGrid};
use crate::domain::{Kind, TabTrack, Video, VideoId};
use crate::error::Error;
use crate::http::Transport;
use crate::score::{Score, Track};
use crate::songsterr::{self, Listed, Meta};

/// A guitar or bass part of the tab.
#[derive(Clone, Debug)]
pub struct Part {
    /// The track's id in the score.
    pub index: usize,
    pub name: String,
    pub kind: Kind,
    pub tuning_name: String,
    pub strings: usize,
    pub capo: i64,
    /// Notes and chords.
    pub notes: usize,
    /// How busy the part is in each played measure, 0 to 1.
    pub density: Vec<f32>,
    pub(crate) tab: TabTrack,
    pub(crate) timing: TimingGrid,
    /// The chart at the tab's own tempo.
    pub(crate) chart: Chart,
}

/// Where a song's tab comes from.
#[derive(Clone, Debug)]
pub enum SongOrigin {
    Songsterr {
        id: u64,
        revision: Option<i64>,
        /// The hash of Songsterr's own sound, when it has one.
        synth: Option<String>,
        /// Every listed track that sounds: Songsterr's own sound has a stem for each.
        sounding: Vec<usize>,
        videos: Vec<Video>,
    },
    /// A score file of the player's own, with its sync times when it has them.
    LocalScore { id: String, sync: Option<Vec<f64>> },
}

#[derive(Clone, Debug)]
pub struct Song {
    pub title: String,
    pub artist: String,
    pub transcriber: String,
    pub parts: Vec<Part>,
    pub origin: SongOrigin,
    /// Played measures, repeats written out.
    pub measures: usize,
    /// The song's length at the tab's own tempo.
    pub seconds: f64,
    pub(crate) timing: TimingGrid,
}

impl Song {
    /// The song's number on Songsterr.
    pub fn songsterr_id(&self) -> Option<u64> {
        match self.origin {
            SongOrigin::Songsterr { id, .. } => Some(id),
            SongOrigin::LocalScore { .. } => None,
        }
    }

    /// The videos Songsterr has synced to the tab.
    pub fn videos(&self) -> &[Video] {
        match &self.origin {
            SongOrigin::Songsterr { videos, .. } => videos,
            SongOrigin::LocalScore { .. } => &[],
        }
    }

    /// Videos to try, best first: the song's main video, then the others by how completely they are synced.
    pub fn primary_videos(&self) -> Vec<Video> {
        let mut list = self.videos().to_vec();
        list.sort_by_key(|v| {
            (
                v.feature.is_some(),
                (self.measures as i64 - v.points.len() as i64).abs(),
            )
        });
        list.dedup_by(|a, b| a.id == b.id);
        list
    }

    /// The videos to try for a recording: the one asked for, else the primary ones.
    pub(crate) fn candidates(&self, wanted: Option<&VideoId>) -> Vec<Video> {
        let Some(id) = wanted else {
            return self.primary_videos();
        };
        let known = self.videos().iter().find(|v| &v.id == id).cloned();
        vec![known.unwrap_or(Video {
            id: id.clone(),
            feature: None,
            points: Vec::new(),
        })]
    }

    /// How long the song runs, and whether that is the recording's time (else it is the tab's own tempo).
    pub fn length(&self) -> (f64, bool) {
        match self
            .primary_videos()
            .first()
            .filter(|v| v.points.len() >= 2)
        {
            Some(v) => (
                *chart::slot_times(&self.timing.nominal(), &v.points)
                    .0
                    .last()
                    .unwrap_or(&self.seconds),
                true,
            ),
            None => (self.seconds, false),
        }
    }

    /// Songsterr can play this tab with its own sound.
    pub fn has_songsterr_sound(&self) -> bool {
        matches!(
            self.origin,
            SongOrigin::Songsterr {
                synth: Some(_),
                revision: Some(_),
                ..
            }
        )
    }

    /// Whether track `index` of the score is one of the song's parts.
    pub fn has_part(&self, index: usize) -> bool {
        self.parts.iter().any(|p| p.index == index)
    }

    /// The parts picked when a song opens: the kind asked for, else everything.
    pub fn parts_of(&self, kind: Option<Kind>) -> Vec<usize> {
        let of_kind: Vec<usize> = self
            .parts
            .iter()
            .filter(|p| Some(p.kind) == kind)
            .map(|p| p.index)
            .collect();
        if of_kind.is_empty() {
            self.parts.iter().map(|p| p.index).collect()
        } else {
            of_kind
        }
    }

    /// The stems a pack of Songsterr's sound gets for the parts `picked`: each part on its own, the rest of the
    /// band while a sounding track is left out, and the full mix.
    pub fn stem_plan(&self, picked: &[usize]) -> Vec<PlannedStem<'_>> {
        let SongOrigin::Songsterr { sounding, .. } = &self.origin else {
            return Vec::new();
        };
        let mut plan: Vec<PlannedStem> = self
            .parts
            .iter()
            .filter(|p| picked.contains(&p.index))
            .map(PlannedStem::Part)
            .collect();
        if sounding.iter().any(|t| !picked.contains(t)) {
            plan.push(PlannedStem::Backing);
        }
        plan.push(PlannedStem::Full);
        plan
    }

    /// How many sync points the recording a pack would fetch has, when there is one.
    pub fn sync_summary(&self) -> Option<usize> {
        self.primary_videos().first().map(|v| v.points.len())
    }
}

/// One stem of a pack of Songsterr's sound, before it is made.
#[derive(Clone, Copy, Debug)]
pub enum PlannedStem<'a> {
    Part(&'a Part),
    /// The sounding tracks not picked.
    Backing,
    /// Every sounding track.
    Full,
}

impl PlannedStem<'_> {
    /// The backing stem's name in quickRS's mixer.
    pub const BACKING_NAME: &'static str = "Rest of the band";
    /// The full mix's name in quickRS's mixer.
    pub const FULL_NAME: &'static str = "Full mix";
}

/// What a player typed to name a song: a Songsterr link or song number, or a score file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SongInput {
    /// A Songsterr song, and the instrument its link names.
    Songsterr {
        id: u64,
        kind: Option<Kind>,
    },
    Score(PathBuf),
}

impl SongInput {
    pub fn parse(text: &str) -> Result<SongInput, Error> {
        let path = Path::new(text);
        if !text.contains("://")
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            return Ok(SongInput::Score(path.to_path_buf()));
        }
        let id = songsterr::song_id_of(text)
            .ok_or_else(|| Error::new("That isn't a Songsterr link or song number.", ""))?;
        Ok(SongInput::Songsterr {
            id,
            kind: songsterr::instrument_in_link(text),
        })
    }
}

/// Load the song an input names.
pub fn load(input: &SongInput, net: &dyn Transport) -> Result<Song, Error> {
    match input {
        SongInput::Songsterr { id, .. } => load_song(*id, net),
        SongInput::Score(path) => load_score(path),
    }
}

/// Fetch a song's guitar and bass parts and the videos synced to it.
pub fn load_song(song_id: u64, net: &dyn Transport) -> Result<Song, Error> {
    let meta = songsterr::meta(song_id, net)?;
    let fretted: Vec<usize> = fretted(&Meta::parse(&meta).tracks)
        .map(|(i, _)| i)
        .collect();
    if fretted.is_empty() {
        return Err(Error::new(
            "This tab has no guitar or bass part to convert.",
            "",
        ));
    }
    let stopped = || songsterr::unreachable("the download stopped");
    let (tracks, videos) = std::thread::scope(|scope| {
        let videos = scope.spawn(|| songsterr::video_list(&meta, net));
        let handles: Vec<_> = fretted
            .iter()
            .map(|&i| {
                scope.spawn({
                    let meta = &meta;
                    move || songsterr::track(meta, i, net)
                })
            })
            .collect();
        let tracks: Vec<Result<Value, Error>> = handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err(stopped())))
            .collect();
        (tracks, videos.join().unwrap_or_else(|_| Err(stopped())))
    });
    let tracks = tracks.into_iter().collect::<Result<Vec<_>, _>>()?;
    songsterr_song(song_id, &meta, tracks, videos?)
}

/// Read a score file.
pub fn load_score(path: &Path) -> Result<Song, Error> {
    let score = Score::read(path)?;
    assemble(
        score.title,
        score.artist,
        score.transcriber,
        score.tracks,
        SongOrigin::LocalScore {
            id: score.id,
            sync: score.sync,
        },
    )
}

/// Assemble a Songsterr song from its listing, its fretted tracks in listing order, and its synced videos.
pub fn song_from(meta: &Value, tracks: Vec<Value>, videos: Vec<Value>) -> Result<Song, Error> {
    let id = meta["songId"].as_u64().ok_or_else(|| {
        Error::new(
            "Songsterr's listing has no song number.",
            "Check the link and try again.",
        )
    })?;
    songsterr_song(id, meta, tracks, videos)
}

/// The listed tracks tabpak can chart, with their kind.
fn fretted(listed: &[Listed]) -> impl Iterator<Item = (usize, Kind)> + '_ {
    listed
        .iter()
        .enumerate()
        .filter_map(|(index, track)| Some((index, track.kind?)))
}

fn songsterr_song(
    id: u64,
    meta: &Value,
    tracks: Vec<Value>,
    videos: Vec<Value>,
) -> Result<Song, Error> {
    let listing = Meta::parse(meta);
    let picked: Vec<(usize, Kind)> = fretted(&listing.tracks).collect();
    if tracks.len() != picked.len() {
        return Err(Error::new(
            "Some guitar or bass parts of this tab are missing.",
            "",
        ));
    }
    let ids: Vec<usize> = picked.iter().map(|(index, _)| *index).collect();
    let names = part_names(&listing.tracks, &ids);
    let tracks = picked
        .into_iter()
        .zip(names)
        .zip(tracks)
        .map(|(((index, kind), name), data)| {
            let tab = TabTrack::new(kind, data)
                .map_err(|error| Error::new(format!("Track {index} of this tab {error}"), ""))?;
            Ok(Track {
                id: index,
                name,
                tab,
            })
        })
        .collect::<Result<_, Error>>()?;
    let origin = SongOrigin::Songsterr {
        id,
        revision: listing.revision,
        synth: listing.synth,
        sounding: (0..listing.tracks.len())
            .filter(|&i| listing.tracks[i].sounding)
            .collect(),
        videos: songsterr::videos(&videos),
    };
    assemble(
        listing.title,
        listing.artist,
        listing.transcriber,
        tracks,
        origin,
    )
}

/// The song's timing from its first track, and every track whose measures line up with it and that has notes
/// as a part.
fn assemble(
    title: String,
    artist: String,
    transcriber: String,
    tracks: Vec<Track>,
    origin: SongOrigin,
) -> Result<Song, Error> {
    let local = matches!(origin, SongOrigin::LocalScore { .. });
    let first = tracks.first().ok_or_else(|| {
        if local {
            Error::new(
                "The score has no guitar or bass part to convert.",
                "Add a guitar or bass track.",
            )
        } else {
            Error::new("This tab has no guitar or bass part to convert.", "")
        }
    })?;
    let order = chart::play_order(&first.tab);
    if let SongOrigin::LocalScore {
        sync: Some(points), ..
    } = &origin
        && points.len() != order.len()
    {
        return Err(Error::new(
            format!(
                "The score has {} sync times for {} played measures.",
                points.len(),
                order.len()
            ),
            "Give each played measure one time.",
        ));
    }
    let timing = TimingGrid::new(&first.tab, order)?;
    let (starts, _) = chart::slot_times(&timing.nominal(), &[]);

    let mut parts = Vec::new();
    for Track {
        id: index,
        name,
        tab,
    } in tracks
    {
        let own_order = chart::play_order(&tab);
        if own_order.len() != timing.order.len() {
            continue; // a part whose measures don't line up with the song's can't be placed in time
        }
        let own_timing = TimingGrid::new(&tab, own_order)?;
        let chart = Chart::build(&tab, &own_timing, &starts, &name)?;
        if chart.count() == 0 {
            continue;
        }
        parts.push(Part {
            index,
            name,
            kind: tab.kind,
            tuning_name: chart::tuning_name(&chart.tuning, tab.kind),
            strings: tab.strings(),
            capo: tab.capo,
            notes: chart.count(),
            density: chart::density(&tab, &own_timing.order),
            tab,
            timing: own_timing,
            chart,
        });
    }
    if parts.is_empty() {
        return Err(if local {
            Error::new(
                "The guitar and bass parts of this score have no playable notes.",
                "Check the notes in the played measures.",
            )
        } else {
            Error::new("The guitar and bass parts of this tab are empty.", "")
        });
    }
    Ok(Song {
        title,
        artist,
        transcriber,
        parts,
        origin,
        measures: timing.order.len(),
        seconds: *starts.last().unwrap_or(&0.0),
        timing,
    })
}

/// Display names: two parts with one name are told apart by their instrument, else by a number.
fn part_names(listed: &[Listed], picked: &[usize]) -> Vec<String> {
    // a part the tabber left unnamed goes by its instrument
    let named = |j: usize| {
        Some(listed[j].name.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| listed[j].instrument.clone())
    };
    picked
        .iter()
        .map(|&i| {
            let name = named(i);
            let same: Vec<usize> = picked
                .iter()
                .copied()
                .filter(|&j| named(j) == name)
                .collect();
            if same.len() < 2 {
                return name;
            }
            let mut instruments: Vec<&str> = same
                .iter()
                .map(|&j| listed[j].instrument.as_str())
                .collect();
            instruments.sort();
            instruments.dedup();
            if instruments.len() > 1 {
                format!("{name} ({})", listed[i].instrument)
            } else {
                format!(
                    "{name} {}",
                    same.iter().position(|&j| j == i).unwrap_or(0) + 1
                )
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/song.json")).unwrap()
    }

    #[test]
    fn videos_with_a_bad_id_are_left_out_of_the_song() {
        let fixture = fixture();
        let videos = ["abcXYZ01234", "../../../..", "%(ext)s0123", ""]
            .map(|id| json!({"videoId": id}))
            .to_vec();
        let song = song_from(
            &fixture["meta"],
            fixture["tracks"].as_array().unwrap().clone(),
            videos,
        )
        .unwrap();
        let ids: Vec<&str> = song.videos().iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids, ["abcXYZ01234"]);
    }

    #[test]
    fn same_named_parts_are_told_apart() {
        let meta = json!({"tracks": [
            {"name": "Electric Guitar", "instrument": "Distortion Guitar"},
            {"name": "Electric Guitar", "instrument": "Overdriven Guitar"},
            {"name": "Bass", "instrument": "Electric Bass (finger)"},
            {"name": "Bass", "instrument": "Electric Bass (finger)"},
            {"name": "Lead", "instrument": "Distortion Guitar"},
        ]});
        assert_eq!(
            part_names(&Meta::parse(&meta).tracks, &[0, 1, 2, 3, 4]),
            [
                "Electric Guitar (Distortion Guitar)",
                "Electric Guitar (Overdriven Guitar)",
                "Bass 1",
                "Bass 2",
                "Lead"
            ]
        );
    }

    #[test]
    fn only_sounding_guitars_and_basses_are_parts() {
        let kinds = |tracks: Value| -> Vec<Option<Kind>> {
            let meta = json!({ "tracks": tracks });
            Meta::parse(&meta).tracks.iter().map(|t| t.kind).collect()
        };
        assert_eq!(
            kinds(json!([
                {"instrumentId": 30, "tuning": [64, 59, 55, 50, 45, 40]},
                {"instrumentId": 1024, "tuning": []},
                {"instrumentId": 30, "tuning": [64, 59, 55, 50, 45, 40], "isEmpty": true},
                {"instrumentId": 16, "tuning": [64, 59, 55, 50]},
            ])),
            [Some(Kind::Guitar), None, None, None]
        );
    }

    #[test]
    fn a_local_score_and_a_link_read_as_their_inputs() {
        assert_eq!(
            SongInput::parse("https://www.songsterr.com/a/wsa/x-bass-tab-s12"),
            Ok(SongInput::Songsterr {
                id: 12,
                kind: Some(Kind::Bass)
            })
        );
        assert_eq!(
            SongInput::parse("song.JSON"),
            Ok(SongInput::Score(PathBuf::from("song.JSON")))
        );
        assert_eq!(
            SongInput::parse("master of puppets")
                .unwrap_err()
                .to_string(),
            "That isn't a Songsterr link or song number."
        );
    }

    #[test]
    fn the_backing_track_is_planned_only_while_a_sounding_track_is_left_out() {
        let fixture = fixture();
        let tracks = fixture["tracks"].as_array().unwrap().clone();
        let plan = |meta: &Value, picked: &[usize]| -> Vec<String> {
            let song = song_from(meta, tracks.clone(), Vec::new()).unwrap();
            song.stem_plan(picked)
                .into_iter()
                .map(|stem| match stem {
                    PlannedStem::Part(part) => part.name.clone(),
                    PlannedStem::Backing => "backing".into(),
                    PlannedStem::Full => "full".into(),
                })
                .collect()
        };
        let band = &fixture["meta"];
        assert_eq!(plan(band, &[0, 1]), ["Part 1", "Part 2", "backing", "full"]);
        let mut duo = band.clone();
        duo["tracks"].as_array_mut().unwrap().truncate(2);
        assert_eq!(plan(&duo, &[0, 1]), ["Part 1", "Part 2", "full"]);
        assert_eq!(plan(&duo, &[1]), ["Part 2", "backing", "full"]);
    }

    #[test]
    fn the_sync_summary_counts_the_main_video() {
        let fixture = fixture();
        let tracks = fixture["tracks"].as_array().unwrap().clone();
        let videos = vec![
            json!({"videoId": "abcXYZ01234", "feature": "alternative", "points": [0.0, 1.0, 2.0]}),
            json!({"videoId": "abcXYZ01235", "points": [0.0]}),
        ];
        let song = song_from(&fixture["meta"], tracks.clone(), videos).unwrap();
        assert_eq!(song.sync_summary(), Some(1));
        let bare = song_from(&fixture["meta"], tracks, Vec::new()).unwrap();
        assert_eq!(bare.sync_summary(), None);
    }
}
