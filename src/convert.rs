//! One song from Songsterr to a feedpak: load its parts, fetch the audio, place the notes on it, write the file.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use serde_json::{Value, json};

use crate::audio::{
    self,
    stems::{MixError, Processing},
};
use crate::chart::{self, Chart, TimingGrid};
pub use crate::domain::Kind;
use crate::domain::{TabTrack, has_chartable_tuning};
use crate::feedpak::{
    self,
    CompressionMethod::{Deflated, Stored},
    Entry,
};
use crate::score::{Score, Track};
use crate::songsterr;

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
    tab: TabTrack,
    timing: TimingGrid,
    /// The chart at the tab's own tempo.
    chart: Chart,
}

/// A YouTube video Songsterr has synced to the tab: one time per played measure.
#[derive(Clone, Debug)]
pub struct Video {
    pub id: String,
    /// None for the song's main video; "alternative", "backing", "playthrough" and the like otherwise.
    pub feature: Option<String>,
    pub points: Vec<f64>,
}

#[derive(Clone, Debug)]
pub struct Song {
    pub id: Option<u64>,
    pub revision: Option<i64>,
    pub title: String,
    pub artist: String,
    pub transcriber: String,
    pub parts: Vec<Part>,
    pub videos: Vec<Video>,
    /// Played measures, repeats written out.
    pub measures: usize,
    /// The song's length at the tab's own tempo.
    pub seconds: f64,
    /// Every sounding track's number: what Songsterr's own sound has a stem for.
    sounding: Vec<usize>,
    synth: Option<String>,
    score_id: Option<String>,
    sync: Vec<f64>,
    timing: TimingGrid,
}

impl Song {
    /// How long the song runs, and whether that is the recording's time (else it is the tab's own tempo).
    pub fn length(&self) -> (f64, bool) {
        let nominal = self.timing.nominal();
        match candidates(self, None)
            .first()
            .filter(|v| v.points.len() >= 2)
        {
            Some(v) => (
                *chart::slot_times(&nominal, &v.points)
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
        self.synth.is_some() && self.id.is_some() && self.revision.is_some()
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
}

/// The kind of a listed track tabpak can chart.
fn fretted(track: &Value) -> Option<Kind> {
    Kind::of_track(track).filter(|_| has_chartable_tuning(track))
}

fn fretted_tracks(meta: &Value) -> impl Iterator<Item = (usize, Kind)> + '_ {
    meta["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, track)| Some((index, fretted(track)?)))
}

/// Display names: two parts with one name are told apart by their instrument, else by a number.
fn part_names(meta: &Value, picked: &[usize]) -> Vec<String> {
    let field = |i: usize, key: &str| meta["tracks"][i][key].as_str().unwrap_or("").to_string();
    picked
        .iter()
        .map(|&i| {
            // a part the tabber left unnamed goes by its instrument
            let named = |j: usize| {
                Some(field(j, "name").trim().to_string())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| field(j, "instrument"))
            };
            let name = named(i);
            let same: Vec<usize> = picked
                .iter()
                .copied()
                .filter(|&j| named(j) == name)
                .collect();
            if same.len() < 2 {
                return name;
            }
            let mut instruments: Vec<String> =
                same.iter().map(|&j| field(j, "instrument")).collect();
            instruments.sort();
            instruments.dedup();
            if instruments.len() > 1 {
                format!("{name} ({})", field(i, "instrument"))
            } else {
                format!(
                    "{name} {}",
                    same.iter().position(|&j| j == i).unwrap_or(0) + 1
                )
            }
        })
        .collect()
}

fn offline(e: String) -> String {
    if e == "not found" {
        "Songsterr has no tab at this link. Check the link and try again.".into()
    } else if e == "http status: 403" {
        "Songsterr denied access (403). Open the tab on Songsterr to check access.".into()
    } else {
        format!("Songsterr didn't answer ({e}). Check the connection and try again.")
    }
}

/// Fetch a song's guitar and bass parts and the videos synced to it.
pub fn load_song(song_id: u64) -> Result<Song, String> {
    load_song_with(song_id, &songsterr::http_get)
}

pub(crate) fn load_song_with(
    song_id: u64,
    get: &(impl Fn(&str) -> Result<Vec<u8>, String> + Sync),
) -> Result<Song, String> {
    let meta = songsterr::meta_with(song_id, get).map_err(offline)?;
    let fretted: Vec<_> = fretted_tracks(&meta).collect();
    if fretted.is_empty() {
        return Err("This tab has no guitar or bass part to convert.".into());
    }
    let (tracks, videos) = std::thread::scope(|scope| {
        let videos = scope.spawn(|| songsterr::videos_with(&meta, get));
        let handles: Vec<_> = fretted
            .iter()
            .map(|&(i, _)| {
                scope.spawn({
                    let meta = &meta;
                    move || songsterr::track_with(meta, i, get)
                })
            })
            .collect();
        let tracks: Vec<Result<Value, String>> = handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err("the download stopped".into()))
            })
            .collect();
        (tracks, videos.join().unwrap_or_else(|_| Ok(Vec::new())))
    });
    let tracks: Vec<Value> = tracks
        .into_iter()
        .collect::<Result<_, _>>()
        .map_err(offline)?;
    let mut song = song_from(&meta, tracks, videos.unwrap_or_default())?;
    song.id = Some(song_id);
    Ok(song)
}

pub(crate) fn load_score(path: &Path) -> Result<Song, String> {
    let score = Score::read(path)?;
    song_from_document(score, None, Vec::new())
}

/// Assemble a song from its metadata, fretted tracks in metadata order, and synced videos.
pub fn song_from(meta: &Value, tracks: Vec<Value>, videos: Vec<Value>) -> Result<Song, String> {
    let fretted: Vec<(usize, Kind)> = fretted_tracks(meta).collect();
    if tracks.len() != fretted.len() {
        return Err("Some guitar or bass parts of this tab are missing.".into());
    }
    let ids: Vec<usize> = fretted.iter().map(|(id, _)| *id).collect();
    let names = part_names(meta, &ids);
    let tracks = fretted
        .into_iter()
        .zip(names)
        .zip(tracks)
        .map(|(((id, kind), name), data)| {
            let tab = TabTrack::new(kind, data)
                .map_err(|error| format!("Track {id} of this tab {error}"))?;
            Ok(Track { id, name, tab })
        })
        .collect::<Result<_, String>>()?;
    let score = Score {
        id: meta["songId"].to_string(),
        title: meta["title"].as_str().unwrap_or("Untitled").to_string(),
        artist: meta["artist"]
            .as_str()
            .unwrap_or("Unknown artist")
            .to_string(),
        transcriber: meta["author"]["name"]
            .as_str()
            .unwrap_or("Songsterr")
            .to_string(),
        tracks,
        sync: None,
    };
    song_from_document(score, Some(meta), videos)
}

fn song_from_document(
    score: Score,
    meta: Option<&Value>,
    videos: Vec<Value>,
) -> Result<Song, String> {
    let first = score.tracks.first().ok_or(if meta.is_none() {
        "The score has no guitar or bass part to convert. Add a guitar or bass track."
    } else {
        "This tab has no guitar or bass part to convert."
    })?;
    let order = chart::play_order(&first.tab);
    if let Some(points) = &score.sync
        && points.len() != order.len()
    {
        return Err(format!(
            "The score has {} sync times for {} played measures. Give each played measure one time.",
            points.len(),
            order.len()
        ));
    }
    let timing = TimingGrid::new(&first.tab, order)?;
    let (starts, _) = chart::slot_times(&timing.nominal(), &[]);

    let mut parts = Vec::new();
    for Track {
        id: index,
        name,
        tab,
    } in score.tracks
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
        return Err(if meta.is_none() {
            "The guitar and bass parts of this score have no playable notes. Check the notes in the played measures."
        } else {
            "The guitar and bass parts of this tab are empty."
        }.into());
    }

    let videos = videos
        .iter()
        .filter(|v| v["status"].as_str().unwrap_or("done") == "done")
        .filter_map(|v| {
            Some(Video {
                id: audio::validate_video_id(v["videoId"].as_str()?)
                    .ok()?
                    .to_string(),
                feature: v["feature"].as_str().map(str::to_string),
                points: v["points"]
                    .as_array()
                    .map(|p| p.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default(),
            })
        })
        .collect();
    let listed = meta
        .and_then(|m| m["tracks"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let synth = meta
        .and_then(|m| {
            m["audios"]["current"]["hash"]
                .as_str()
                .or(m["audioV4"].as_str())
        })
        .filter(|s| !s.is_empty());
    Ok(Song {
        id: meta.and_then(|m| m["songId"].as_u64()),
        revision: meta.and_then(|m| m["revisionId"].as_i64()),
        title: score.title,
        artist: score.artist,
        transcriber: score.transcriber,
        parts,
        videos,
        measures: timing.order.len(),
        seconds: *starts.last().unwrap_or(&0.0),
        sounding: (0..listed.len())
            .filter(|&i| !listed[i]["isEmpty"].as_bool().unwrap_or(false))
            .collect(),
        synth: synth.map(str::to_string),
        score_id: meta.is_none().then_some(score.id),
        sync: score.sync.unwrap_or_default(),
        timing,
    })
}

/// Where the song's audio comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The first synced YouTube video that downloads: the real recording.
    Recording,
    /// This YouTube video.
    Video(String),
    /// Songsterr's own sound, one stem per instrument.
    Songsterr,
    /// The player's own audio file.
    File(PathBuf),
}

#[derive(Clone, Debug)]
pub struct Request {
    /// Part numbers to convert.
    pub parts: Vec<usize>,
    pub source: Source,
    pub out_dir: PathBuf,
    /// Seconds to move every note later (negative: earlier): for a file of the player's own that starts
    /// earlier or later than the video Songsterr synced.
    pub offset: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Audio,
    Sync,
    Pack,
}

#[derive(Clone, Debug)]
pub struct Done {
    pub path: PathBuf,
    /// Each converted part and its count of notes and chords.
    pub parts: Vec<(String, usize)>,
    pub seconds: f64,
    /// "YouTube vnNCygVlHcI", "Songsterr sound", "your file".
    pub audio: String,
    pub points: usize,
    pub measures: usize,
    /// Things that went another way than asked: a video that was skipped, measures without sync.
    pub notes: Vec<String>,
    /// Songsterr sound only: of the places where a part's sound starts after silence, how many have a note
    /// there, and how many places there are.
    pub in_step: Option<(usize, usize)>,
    /// The check found a part whose notes and sound are apart; `notes` starts with which.
    pub out_of_step: bool,
}

/// How many of the places where a part's sound starts have a note of its chart there. Songsterr's sound trails
/// its note by a few milliseconds, and leads it by up to 50 when the note slides in.
fn notes_at(places: &[f64], times: &[f64]) -> usize {
    let has_note = |t: f64| {
        times
            .get(times.partition_point(|&n| n < t - 0.03))
            .is_some_and(|&n| n <= t + 0.06)
    };
    places.iter().filter(|&&t| has_note(t)).count()
}

/// Whether a part's notes and its sound are apart: more than a quarter of the checked places have no note (one
/// stray click in the sound is not enough), or the last note comes after the sound has ended.
fn apart(places: usize, hits: usize, last_note: Option<f64>, last_sound: f64) -> bool {
    let misses = places - hits;
    (misses >= 2 && misses * 4 > places) || last_note.is_some_and(|t| t > last_sound + 0.1)
}

/// Videos to try, best first: the song's main video, then the others by how completely they are synced.
fn candidates(song: &Song, wanted: Option<&str>) -> Vec<Video> {
    if let Some(id) = wanted {
        let known = song.videos.iter().find(|v| v.id == id).cloned();
        return vec![known.unwrap_or(Video {
            id: id.to_string(),
            feature: None,
            points: Vec::new(),
        })];
    }
    let mut list = song.videos.clone();
    list.sort_by_key(|v| {
        (
            v.feature.is_some(),
            (song.measures as i64 - v.points.len() as i64).abs(),
        )
    });
    list.dedup_by(|a, b| a.id == b.id);
    list
}

fn stem_download_error(error: String) -> String {
    format!("Songsterr's sound didn't download ({error}). Try again, or use the recording.")
}

/// Download Songsterr's sound for every sounding track.
fn songsterr_stems(
    song: &Song,
    get: &(impl Fn(&str) -> Result<Vec<u8>, String> + Sync),
    report: &mut dyn FnMut(f32),
) -> Result<Vec<(usize, Vec<u8>)>, String> {
    let (Some(id), Some(revision), Some(hash)) = (song.id, song.revision, song.synth.as_deref())
    else {
        return Err(
            "Songsterr has no sound of its own for this tab. Use the recording instead.".into(),
        );
    };
    let (tx, rx) = mpsc::channel();
    let total = song.sounding.len();
    std::thread::scope(|scope| {
        for lane in 0..4 {
            let tx = tx.clone();
            scope.spawn(move || {
                for &track in song.sounding.iter().skip(lane).step_by(4) {
                    let url = format!(
                        "https://audio4-1.songsterr.com/{id}/{revision}/{hash}/100/s/{track}.opus"
                    );
                    let _ = tx.send((track, get(&url)));
                }
            });
        }
        drop(tx);
        let mut stems = Vec::new();
        for (done, (track, data)) in rx.iter().enumerate() {
            report((done + 1) as f32 / total.max(1) as f32);
            match data {
                Ok(data) => stems.push((track, data)),
                Err(e) if song.parts.iter().any(|p| p.index == track) => {
                    return Err(stem_download_error(e));
                }
                Err(_) => {}
            }
        }
        Ok(stems)
    })
}

fn json_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

/// Convert the picked parts and write the feedpak. `report` gets each step and how far it is (0 to 1, or
/// negative when there is no telling).
pub fn convert(
    song: &Song,
    req: &Request,
    report: &mut dyn FnMut(Step, f32),
) -> Result<Done, String> {
    convert_with(song, req, &songsterr::http_get, report)
}

/// Convert with a supplied fetcher for Songsterr stems and video thumbnails.
pub fn convert_with(
    song: &Song,
    req: &Request,
    get: &(impl Fn(&str) -> Result<Vec<u8>, String> + Sync),
    report: &mut dyn FnMut(Step, f32),
) -> Result<Done, String> {
    convert_with_stem_cancel(song, req, get, report, &|| false)
}

/// Convert with a supplied fetcher and poll for cancellation while processing Songsterr stems.
pub fn convert_with_stem_cancel(
    song: &Song,
    req: &Request,
    get: &(impl Fn(&str) -> Result<Vec<u8>, String> + Sync),
    report: &mut dyn FnMut(Step, f32),
    cancelled: &dyn Fn() -> bool,
) -> Result<Done, String> {
    convert_with_processing(song, req, get, report, &Processing::new(cancelled))
}

fn convert_with_processing(
    song: &Song,
    req: &Request,
    get: &(impl Fn(&str) -> Result<Vec<u8>, String> + Sync),
    report: &mut dyn FnMut(Step, f32),
    processing: &Processing<'_>,
) -> Result<Done, String> {
    if !req.offset.is_finite() {
        return Err("The offset must be a finite number of seconds.".into());
    }
    if let Source::Video(id) = &req.source {
        audio::validate_video_id(id)?;
    }
    if song.score_id.is_some() && !matches!(req.source, Source::File(_)) {
        return Err("A local score needs its own audio file. Use --audio <file>.".into());
    }
    let picked: Vec<&Part> = song
        .parts
        .iter()
        .filter(|p| req.parts.contains(&p.index))
        .collect();
    if picked.is_empty() {
        return Err("Pick at least one part.".into());
    }
    let nominal = song.timing.nominal();
    let mut notes = Vec::new();
    let scratch =
        tempfile::tempdir().map_err(|e| format!("Couldn't make a working folder ({e})."))?;

    // 1. the audio
    report(Step::Audio, 0.0);
    let mut video: Option<Video> = None;
    let mut stems = Vec::new();
    let mut recording = None;
    let (label, kind) = match &req.source {
        Source::Songsterr => {
            stems = songsterr_stems(song, get, &mut |f| report(Step::Audio, f))?;
            ("Songsterr sound".to_string(), "songsterr")
        }
        Source::File(path) => {
            recording = Some(audio::prepare_for_pack(path, scratch.path()).map_err(|e| {
                format!(
                    "That audio file didn't open: {e}. Pick an MP3, M4A, FLAC, WAV or OGG file."
                )
            })?);
            video = candidates(song, None).into_iter().next();
            ("your file".to_string(), "file")
        }
        Source::Recording | Source::Video(_) => {
            let wanted = if let Source::Video(id) = &req.source {
                Some(id.as_str())
            } else {
                None
            };
            for v in candidates(song, wanted) {
                match audio::download(&v.id, scratch.path(), &mut |f| report(Step::Audio, f * 0.9))
                {
                    Ok(path) => match audio::prepare_for_pack(&path, scratch.path()) {
                        Ok(audio) => {
                            recording = Some(audio);
                            video = Some(v);
                            break;
                        }
                        Err(e) => notes.push(format!("Video {} skipped: {e}", v.id)),
                    },
                    Err(e) if e.contains("isn't installed") => return Err(e),
                    Err(e) => notes.push(format!("Video {} skipped: {e}", v.id)),
                }
            }
            let Some(v) = &video else {
                let why = if song.videos.is_empty() {
                    "Songsterr has no video synced to this tab"
                } else {
                    "None of this song's videos downloaded"
                };
                return Err(format!(
                    "{why}. Use Songsterr's sound or your own audio file instead."
                ));
            };
            (format!("YouTube {}", v.id), "youtube")
        }
    };
    let points = video
        .as_ref()
        .map_or(song.sync.as_slice(), |v| v.points.as_slice());

    // 2. the notes on the audio
    report(Step::Sync, -1.0);
    let (mut starts, unsynced) = chart::slot_times(&nominal, points);
    if unsynced > 0 {
        notes.push(format!(
            "{unsynced} of {} measures have no sync point; they follow the tab's tempo.",
            song.measures
        ));
    }
    if song.score_id.is_some() && points.is_empty() {
        notes.push(
            "The score has no sync times. The notes follow its tempo from the start of the file."
                .into(),
        );
    } else if song.score_id.is_none() && points.is_empty() && req.source != Source::Songsterr {
        notes.push("Songsterr has no sync for this audio: the notes follow the tab's tempo from the start of the file.".into());
    } else if video.is_some() && matches!(req.source, Source::File(_)) && req.offset == 0.0 {
        notes.push("The notes follow Songsterr's sync for the song's video. If your file starts earlier or later, convert again with an offset.".into());
    }
    starts.iter_mut().for_each(|t| *t += req.offset);

    // 3. the pack
    report(Step::Pack, 0.0);
    let (nominal_starts, _) = chart::slot_times(&nominal, &[]);
    let guitar_ids = ["lead".to_string(), "rhythm".to_string()]
        .into_iter()
        .chain((3..).map(|k| format!("guitar{k}")));
    let bass_ids = ["bass".to_string()]
        .into_iter()
        .chain((2..).map(|k| format!("bass{k}")));
    let (mut guitar_ids, mut bass_ids) = (guitar_ids, bass_ids);
    let mut files = Vec::new();
    let (mut entries, mut done_parts, mut part_stems) = (Vec::new(), Vec::new(), Vec::new());
    for part in &picked {
        let id = if part.kind == Kind::Bass {
            bass_ids.next()
        } else {
            guitar_ids.next()
        }
        .unwrap_or_default();
        let rebuilt;
        let chart = if starts == nominal_starts {
            &part.chart
        } else {
            rebuilt = Chart::build(&part.tab, &part.timing, &starts, &part.name)?;
            &rebuilt
        };
        let path = format!("arrangements/{id}.json");
        entries.push(json!({"id": id, "name": part.name, "type": part.kind.label(), "file": path, "tuning": chart.tuning, "capo": chart.capo}));
        files.push(Entry::bytes(path, Deflated, json_bytes(&chart.to_json())));
        done_parts.push((part.name.clone(), chart.count()));
        part_stems.push((
            part.index,
            id,
            part.name.clone(),
            part.kind,
            chart.event_times(),
        ));
    }
    let tracks: Vec<&TabTrack> = song.parts.iter().map(|p| &p.tab).collect();
    let sections = chart::section_marks(&tracks, &song.timing.order, &starts);
    files.push(Entry::bytes(
        "song_timeline.json",
        Deflated,
        json_bytes(&chart::timeline(&song.timing.slots, &starts, sections)),
    ));

    // stems: the recording alone, or each picked part, the rest of the band, and the whole mix
    let (mut in_step, mut out_of_step): (Option<(usize, usize)>, bool) = (None, false);
    let mut stem_entries = Vec::new();
    let seconds = if let Some(audio) = recording {
        let name = "stems/full.ogg";
        stem_entries.push(json!({"id": "full", "file": name, "default": true}));
        files.push(Entry::writer(name, Stored, move |out| {
            std::io::copy(&mut audio.file.reopen()?, out)?;
            Ok(())
        }));
        audio.seconds
    } else {
        let picked: Vec<_> = part_stems.iter().map(|(index, ..)| *index).collect();
        let mut mix = audio::stems::mix(stems, |index| song.parts.iter().any(|p| p.index == index), &picked, scratch.path(), processing)
            .map_err(|error| match error {
                MixError::Decode(error) => stem_download_error(error),
                MixError::Rates(rates) => {
                    let rates = rates.iter().map(|rate| format!("{rate} Hz")).collect::<Vec<_>>().join(", ");
                    format!("Songsterr's stems use different sample rates ({rates}). Use the recording instead.")
                }
                MixError::Empty => "Songsterr's sound came back empty. Try again, or use the recording.".into(),
                MixError::Encode(error) => format!("The audio didn't encode ({error})."),
                MixError::Write(error) => format!("Couldn't save the audio ({error}). Check the free space and try again."),
                MixError::Cancelled => "Songsterr stem processing was cancelled.".into(),
            })?;
        let mut add_stem = |id: &str, name: &str, default: bool, mut data: std::fs::File| {
            let path = format!("stems/{id}.ogg");
            stem_entries.push(json!({"id": id, "file": path, "default": default, "name": name}));
            files.push(Entry::writer(path, Stored, move |out| {
                std::io::copy(&mut data, out)?;
                Ok(())
            }));
        };
        for (index, id, name, kind, times) in &part_stems {
            let Some(audio) = mix.parts.remove(index) else {
                continue;
            };
            // the check: this part's notes against its own sound
            let places: Vec<f64> = audio.starts.into_iter().map(|t| t + req.offset).collect();
            let hits = notes_at(&places, times);
            if apart(
                places.len(),
                hits,
                times.last().copied(),
                audio.last_sound + req.offset,
            ) {
                let found = if places.len() > hits {
                    format!("notes line up at {hits} of {} checked places", places.len())
                } else {
                    "its last note comes after the sound ends".to_string()
                };
                notes.insert(0, format!("{name} is out of step with Songsterr's sound: {found}. Use the recording for this song."));
                out_of_step = true;
            }
            in_step = Some((
                in_step.map_or(0, |(h, _)| h) + hits,
                in_step.map_or(0, |(_, p)| p) + places.len(),
            ));
            // quickRS finds a part's own stem by "bass" or "guitar" in its id and name
            let word = kind.label();
            let shown = if name.to_lowercase().contains(word) {
                name.clone()
            } else {
                format!("{name} ({word})")
            };
            add_stem(id, &shown, true, audio.ogg);
        }
        if let Some(backing) = mix.backing {
            add_stem("backing", "Rest of the band", true, backing);
        }
        add_stem("full", "Full mix", false, mix.full);
        mix.seconds
    };

    let mut manifest = json!({
        "feedpak_version": feedpak::VERSION,
        "title": song.title,
        "artist": song.artist,
    });
    let fields = manifest.as_object_mut().expect("an object");
    if req.source == Source::Songsterr {
        fields.insert("album".into(), json!("Songsterr sound"));
    }
    fields.insert(
        "duration".into(),
        json!((seconds * 1000.0).round() / 1000.0),
    );
    fields.insert(
        "authors".into(),
        json!([{"name": song.transcriber, "role": "transcriber"}]),
    );
    fields.insert("arrangements".into(), Value::Array(entries));
    fields.insert("stems".into(), Value::Array(stem_entries));
    fields.insert("song_timeline".into(), json!("song_timeline.json"));
    let mut cover_ids: Vec<String> = video.iter().map(|v| v.id.clone()).collect();
    cover_ids.extend(candidates(song, None).into_iter().map(|v| v.id));
    if let Some(cover) = cover_ids
        .iter()
        .take(3)
        .find_map(|id| audio::cover_with(id, get))
    {
        files.push(Entry::bytes("cover.jpg", Stored, cover));
        fields.insert("cover".into(), json!("cover.jpg"));
    }
    let video_id = video.as_ref().map(|v| v.id.as_str()).unwrap_or("");
    if let Some(id) = &song.score_id {
        fields.insert("tabpak".into(), json!({"score_id": id}));
    } else {
        fields.insert("songsterr".into(), json!({"song_id": song.id, "revision_id": song.revision, "video_id": video_id, "audio": kind}));
    }
    files.insert(
        0,
        Entry::bytes(
            "manifest.yaml",
            Deflated,
            feedpak::yaml(&manifest).into_bytes(),
        ),
    );

    std::fs::create_dir_all(&req.out_dir)
        .map_err(|e| format!("Couldn't make the songs folder ({e}). Pick another folder."))?;
    let suffix = if req.source == Source::Songsterr {
        " (Songsterr sound)"
    } else {
        ""
    };
    let name = format!(
        "{} - {}{suffix}.feedpak",
        feedpak::safe_name(&song.artist),
        feedpak::safe_name(&song.title)
    );
    let path = req.out_dir.join(name);
    feedpak::write_zip(&path, files).map_err(|e| {
        format!("Couldn't write the song file ({e}). Check the songs folder and try again.")
    })?;
    report(Step::Pack, 1.0);
    Ok(Done {
        path,
        parts: done_parts,
        seconds,
        audio: label,
        points: points.len(),
        measures: song.measures,
        notes,
        in_step,
        out_of_step,
    })
}

/// The folder songs go to unless the player picks another.
pub fn default_songs_dir() -> PathBuf {
    home().join("quickRS-songs")
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// quickRS's settings file on this computer, when quickRS has run here.
pub fn quickrs_config() -> Option<PathBuf> {
    let dirs = fastframe_dirs::Dirs::platform("", "", "quickRS")?;
    let path = dirs.config.join("config.json");
    path.is_file().then_some(path)
}

/// Whether quickRS looks for songs in `dir`. None when quickRS isn't set up here.
pub fn quickrs_knows(dir: &Path) -> Option<bool> {
    let config: Value = serde_json::from_slice(&std::fs::read(quickrs_config()?).ok()?).ok()?;
    let listed = config["library_dirs"].as_array()?;
    Some(
        listed
            .iter()
            .filter_map(Value::as_str)
            .any(|d| Path::new(d) == dir),
    )
}

/// Add `dir` to the folders quickRS looks for songs in.
pub fn quickrs_add(dir: &Path) -> Result<(), String> {
    let path = quickrs_config()
        .ok_or("quickRS isn't set up on this computer yet. Open it once, then try again.")?;
    let mut config: Value =
        serde_json::from_slice(&std::fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let mut listed = config["library_dirs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    listed.push(json!(dir.to_string_lossy()));
    config["library_dirs"] = Value::Array(listed);
    let text = serde_json::to_vec_pretty(&config).map_err(|e| e.to_string())?;
    fastframe_file::write(&path, text)
        .map_err(|e| format!("Couldn't change quickRS's settings ({e})."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Pcm;
    use std::io::Read;

    fn wav(rate: u32, channels: &[Vec<f32>]) -> Vec<u8> {
        let count = channels.len() as u16;
        let bytes = (channels[0].len() * usize::from(count) * 4) as u32;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + bytes).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(3u16.to_le_bytes());
        wav.extend(count.to_le_bytes());
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * u32::from(count) * 4).to_le_bytes());
        wav.extend((count * 4).to_le_bytes());
        wav.extend(32u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(bytes.to_le_bytes());
        for i in 0..channels[0].len() {
            for channel in channels {
                wav.extend(channel[i].to_le_bytes());
            }
        }
        wav
    }

    fn stem_fixture(
        dir: &Path,
        stems: &[Result<Vec<u8>, String>],
        picked: Vec<usize>,
        offset: f64,
    ) -> Result<Done, String> {
        let reference_dir = tempfile::tempdir().unwrap();
        let reference =
            stem_fixture_with(reference_dir.path(), stems, picked.clone(), offset, 1, None);
        let parallel = stem_fixture_with(dir, stems, picked, offset, 4, None);
        match (&reference, &parallel) {
            (Ok(a), Ok(b)) => assert_stem_parity(&a.path, &b.path),
            (Err(a), Err(b)) => assert_eq!(a, b),
            (a, b) => panic!("worker count changed the result: {a:?}, {b:?}"),
        }
        parallel
    }

    #[derive(Clone, Copy)]
    enum StemFault {
        Encode,
        Cancel,
        FullDisk,
    }

    fn stem_fixture_with(
        dir: &Path,
        stems: &[Result<Vec<u8>, String>],
        picked: Vec<usize>,
        offset: f64,
        workers: usize,
        fault: Option<StemFault>,
    ) -> Result<Done, String> {
        let fixture: Value =
            serde_json::from_str(include_str!("../harness/fixtures/song.json")).unwrap();
        let mut meta = fixture["meta"].clone();
        let listed = meta["tracks"].as_array_mut().unwrap();
        listed.resize(stems.len(), json!({"instrumentId": 0}));
        let song = song_from(
            &meta,
            fixture["tracks"].as_array().unwrap().clone(),
            Vec::new(),
        )
        .unwrap();
        let cancelled = || matches!(fault, Some(StemFault::Cancel));
        let mut processing = Processing::new(&cancelled);
        processing.workers = std::num::NonZeroUsize::new(workers).unwrap();
        processing.fault = match fault {
            Some(StemFault::Encode) => Some(audio::stems::Fault::Encode),
            Some(StemFault::FullDisk) => Some(audio::stems::Fault::FullDisk),
            _ => None,
        };
        convert_with_processing(
            &song,
            &Request {
                parts: picked,
                source: Source::Songsterr,
                out_dir: dir.into(),
                offset,
            },
            &|url| {
                let index: usize = url
                    .rsplit('/')
                    .next()
                    .unwrap()
                    .strip_suffix(".opus")
                    .unwrap()
                    .parse()
                    .unwrap();
                stems[index].clone()
            },
            &mut |_, _| {},
            &processing,
        )
    }

    fn damaged_opus() -> Vec<u8> {
        use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};

        let input = include_bytes!("../harness/fixtures/0.opus");
        let mut reader = PacketReader::new(std::io::Cursor::new(input));
        let mut bytes = Vec::new();
        let mut writer = PacketWriter::new(&mut bytes);
        let mut index = 0;
        while let Some(mut packet) = reader.read_packet().unwrap() {
            if index == 80 {
                packet.data = vec![3];
            }
            let end = if packet.last_in_stream() {
                PacketWriteEndInfo::EndStream
            } else if packet.last_in_page() {
                PacketWriteEndInfo::EndPage
            } else {
                PacketWriteEndInfo::NormalPacket
            };
            let (serial, granule) = (packet.stream_serial(), packet.absgp_page());
            writer
                .write_packet(packet.data.into_boxed_slice(), serial, end, granule)
                .unwrap();
            index += 1;
        }
        assert!(index > 80);
        bytes
    }

    fn assert_stem_failure(fault: Option<StemFault>, cause: &str) {
        let dir = tempfile::tempdir().unwrap();
        let sibling = dir.path().join("keep.tmp");
        std::fs::write(&sibling, b"other job").unwrap();
        let source = include_bytes!("../harness/fixtures/0.opus").to_vec();
        let mut stems = vec![Ok(source); 3];
        let pack = stem_fixture_with(dir.path(), &stems, vec![0, 1], 0.0, 2, None)
            .unwrap()
            .path;
        let previous = std::fs::read(&pack).unwrap();
        if fault.is_none() {
            stems[1] = Ok(damaged_opus());
        }
        let started = std::time::Instant::now();
        let error = stem_fixture_with(dir.path(), &stems, vec![0, 1], 0.0, 2, fault).unwrap_err();
        assert!(error.contains(cause), "{error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert_eq!(std::fs::read(&pack).unwrap(), previous);
        assert_eq!(std::fs::read(&sibling).unwrap(), b"other job");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn parallel_stems_report_midstream_decoder_error() {
        assert_stem_failure(None, "opus: packet shorter than its framing requires");
    }

    #[test]
    fn parallel_stems_report_encoder_error() {
        assert_stem_failure(Some(StemFault::Encode), "injected encoder failure");
    }

    #[test]
    fn parallel_stems_stop_when_consumer_cancels() {
        assert_stem_failure(Some(StemFault::Cancel), "stem processing was cancelled");
    }

    #[test]
    fn parallel_stems_report_full_disk() {
        assert_stem_failure(Some(StemFault::FullDisk), "injected disk is full");
    }

    fn read_stem(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Pcm {
        let mut data = Vec::new();
        zip.by_name(name).unwrap().read_to_end(&mut data).unwrap();
        audio::decode_bytes(data, "ogg").unwrap()
    }

    fn assert_samples(actual: Pcm, expected: Pcm, id: &str) {
        assert_eq!(actual.rate, expected.rate, "{id} sample rate");
        assert_eq!(
            actual.channels.len(),
            expected.channels.len(),
            "{id} channels"
        );
        for (a, b) in actual.channels.iter().zip(&expected.channels) {
            assert_eq!(a.len(), b.len(), "{id} frames");
            assert!(
                a.iter().zip(b).all(|(a, b)| a.to_bits() == b.to_bits()),
                "{id} samples differ"
            );
        }
    }

    fn assert_stem_parity(reference: &Path, parallel: &Path) {
        let open = |path| zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        let (mut reference, mut parallel) = (open(reference), open(parallel));
        let stems = |pack: &zip::ZipArchive<std::fs::File>| {
            pack.file_names()
                .map(Result::unwrap)
                .filter(|name| name.starts_with("stems/"))
                .map(std::borrow::Cow::into_owned)
                .collect::<std::collections::BTreeSet<_>>()
        };
        let names = stems(&reference);
        assert_eq!(names, stems(&parallel));
        for name in names {
            assert_samples(
                read_stem(&mut parallel, &name),
                read_stem(&mut reference, &name),
                &name,
            );
        }
    }

    fn assert_stem(path: &Path, id: &str, rate: u32, channels: Vec<Vec<f32>>) {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        let actual = read_stem(&mut zip, &format!("stems/{id}.ogg"));
        let expected =
            audio::decode_bytes(audio::encode_ogg(&Pcm { rate, channels }).unwrap(), "ogg")
                .unwrap();
        assert_eq!(actual.rate, rate);
        assert_samples(actual, expected, id);
    }

    #[test]
    fn rejects_mixed_stem_rates() {
        let dir = tempfile::tempdir().unwrap();
        let stems = [
            Ok(wav(8000, &[vec![0.4; 8000]])),
            Ok(wav(16000, &[vec![0.3; 16000]])),
        ];
        let error = stem_fixture(dir.path(), &stems, vec![0], 0.0).unwrap_err();
        assert!(error.contains("8000") && error.contains("16000"), "{error}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn backing_can_peak_above_one_with_unity_gain() {
        let dir = tempfile::tempdir().unwrap();
        let mut tone = vec![0.0; 8000];
        tone[4000] = 0.9;
        let negative: Vec<_> = tone.iter().map(|x| -*x).collect();
        let stems = [
            Ok(wav(8000, std::slice::from_ref(&negative))),
            Ok(wav(8000, std::slice::from_ref(&tone))),
            Ok(wav(8000, std::slice::from_ref(&tone))),
        ];
        let done = stem_fixture(dir.path(), &stems, vec![0], 0.0).unwrap();
        let backing: Vec<_> = tone.iter().map(|x| x + x).collect();
        assert_eq!(backing[4000], 1.8);
        assert_stem(&done.path, "backing", 8000, vec![backing.clone(), backing]);
        assert_stem(&done.path, "full", 8000, vec![tone.clone(), tone]);
        assert_stem(&done.path, "lead", 8000, vec![negative]);
    }

    #[test]
    fn late_full_peak_sets_gain_for_every_stem_and_keeps_each_length() {
        let dir = tempfile::tempdir().unwrap();
        let mut lead = vec![0.0; 67_100];
        lead[4000] = 0.4;
        lead[66_000] = 0.9;
        lead[67_000] = 0.3;
        let mut backing = vec![0.0; 66_500];
        backing[8000] = 0.4;
        backing[66_000] = 0.9;
        let stems = [
            Ok(wav(8000, &[lead.clone()])),
            Ok(wav(8000, &[backing.clone()])),
        ];
        let done = stem_fixture(dir.path(), &stems, vec![0], 0.0).unwrap();
        assert_eq!(done.seconds, 67_100.0 / 8000.0);
        let gain = 0.98 / 1.8;
        let full: Vec<_> = lead
            .iter()
            .enumerate()
            .map(|(i, x)| (x + backing.get(i).unwrap_or(&0.0)) * gain)
            .collect();
        lead.iter_mut().for_each(|x| *x *= gain);
        backing.iter_mut().for_each(|x| *x *= gain);
        assert_stem(&done.path, "lead", 8000, vec![lead]);
        assert_stem(&done.path, "backing", 8000, vec![backing.clone(), backing]);
        assert_stem(&done.path, "full", 8000, vec![full.clone(), full]);
    }

    #[test]
    fn sums_sorted_tracks_for_full_and_backing_independently() {
        let dir = tempfile::tempdir().unwrap();
        let impulse = |value| {
            let mut channel = vec![0.0; 8000];
            channel[4000] = value;
            channel
        };
        let huge = 2.0_f32.powi(24);
        let stems = [huge, 0.9, -huge, 0.4].map(|value| Ok(wav(8000, &[impulse(value)])));
        let done = stem_fixture(dir.path(), &stems, vec![0], 0.0).unwrap();
        let full = impulse(0.4);
        let backing = impulse((0.9 - huge) + 0.4);
        assert_stem(&done.path, "full", 8000, vec![full.clone(), full]);
        assert_stem(&done.path, "backing", 8000, vec![backing.clone(), backing]);
    }

    #[test]
    fn sync_check_shifts_the_notes_and_the_sound_together() {
        let dir = tempfile::tempdir().unwrap();
        let mut tone = vec![0.0; 16_000];
        for frame in [4000, 8000, 13_336] {
            tone[frame] = 0.8;
        }
        let stems = [Ok(wav(8000, &[tone.clone()])), Ok(wav(8000, &[tone]))];
        for offset in [0.0, -0.25, 0.25] {
            let done = stem_fixture(dir.path(), &stems, vec![0], offset).unwrap();
            assert_eq!(done.in_step, Some((3, 3)), "offset {offset}");
            assert!(!done.out_of_step, "offset {offset}: {:?}", done.notes);
        }
    }

    #[test]
    fn failed_listed_stem_is_fatal_even_unpicked_and_other_failures_are_ignored() {
        let valid = Ok(wav(8000, &[vec![0.5; 8000]]));
        for failure in [
            Err("synthetic fetch failure".into()),
            Ok(b"invalid audio".to_vec()),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let stems = [valid.clone(), failure.clone()];
            for picked in [vec![0], vec![0, 1]] {
                let error = stem_fixture(dir.path(), &stems, picked, 0.0).unwrap_err();
                assert!(error.contains("sound didn't download"), "{error}");
            }
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
            let stems = [valid.clone(), valid.clone(), failure];
            let done = stem_fixture(dir.path(), &stems, vec![0, 1], 0.0).unwrap();
            let zip = zip::ZipArchive::new(std::fs::File::open(done.path).unwrap()).unwrap();
            assert!(zip.index_for_name("stems/backing.ogg").is_none());
        }
    }

    #[test]
    fn online_import_reuses_connections_and_handles_errors() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::{self, BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::time::Duration;

        let gzip = |size| {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
            io::copy(&mut io::repeat(b'x').take(size), &mut encoder).unwrap();
            encoder.finish().unwrap()
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let small = gzip(1);
            let oversized = gzip(64 * 1024 * 1024 + 1);
            let mut responses = [
                ("200 OK", &b"x"[..]),
                ("200 OK", &b"x"[..]),
                ("200 OK", small.as_slice()),
                ("403 Forbidden", &b""[..]),
                ("404 Not Found", &b""[..]),
                ("500 Internal Server Error", &b""[..]),
                ("200 OK", oversized.as_slice()),
            ]
            .into_iter()
            .enumerate()
            .peekable();
            let mut accepted = 0;
            let mut connections_for_three = 0;
            while responses.peek().is_some() {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                accepted += 1;
                let mut reader = BufReader::new(socket);
                while let Some(&(index, (status, body))) = responses.peek() {
                    let mut lines = (&mut reader).lines();
                    let Some(request) = lines.next() else { break };
                    assert!(request.unwrap().starts_with("GET "));
                    assert!(lines.any(|line| line.unwrap().is_empty()));
                    responses.next();
                    if index == 2 {
                        connections_for_three = accepted;
                    }
                    let connection = if index < 2 { "keep-alive" } else { "close" };
                    let socket = reader.get_mut();
                    write!(
                        socket,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: {connection}\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    socket.write_all(body).unwrap();
                    if connection == "close" {
                        break;
                    }
                }
            }
            connections_for_three
        });

        for _ in 0..3 {
            assert_eq!(songsterr::http_get(&url), Ok(b"x".to_vec()));
        }
        let forbidden = songsterr::http_get(&url).map_err(offline);
        let missing = songsterr::http_get(&url).map_err(offline);
        let failed = songsterr::http_get(&url).map_err(offline);
        let oversized = songsterr::http_get(&url).map(|body| body.len());
        assert_eq!(
            (server.join().unwrap(), forbidden, missing, failed, oversized),
            (
                1,
                Err("Songsterr denied access (403). Open the tab on Songsterr to check access.".into()),
                Err("Songsterr has no tab at this link. Check the link and try again.".into()),
                Err("Songsterr didn't answer (http status: 500). Check the connection and try again.".into()),
                Err("the response body is larger than request limit: 67108864".into()),
            )
        );
    }

    #[test]
    fn videos_with_a_bad_id_are_left_out_of_the_song() {
        let fixture: Value =
            serde_json::from_str(include_str!("../harness/fixtures/song.json")).unwrap();
        let videos = ["abcXYZ01234", "../../../..", "%(ext)s0123", ""]
            .map(|id| json!({"videoId": id}))
            .to_vec();
        let song = song_from(
            &fixture["meta"],
            fixture["tracks"].as_array().unwrap().clone(),
            videos,
        )
        .unwrap();
        let ids: Vec<&str> = song.videos.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids, ["abcXYZ01234"]);
    }

    #[test]
    fn a_bad_wanted_video_id_fails_before_any_audio() {
        let fixture: Value =
            serde_json::from_str(include_str!("../harness/fixtures/song.json")).unwrap();
        let song = song_from(
            &fixture["meta"],
            fixture["tracks"].as_array().unwrap().clone(),
            Vec::new(),
        )
        .unwrap();
        let request = Request {
            parts: song.parts_of(None),
            source: Source::Video("abc/XYZ0123".into()),
            out_dir: std::env::temp_dir(),
            offset: 0.0,
        };
        let error = convert_with(
            &song,
            &request,
            &|url| panic!("unexpected request: {url}"),
            &mut |_, _| panic!("conversion started"),
        )
        .unwrap_err();
        assert_eq!(error, audio::validate_video_id("").unwrap_err());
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
            part_names(&meta, &[0, 1, 2, 3, 4]),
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
    fn the_sync_check_tells_in_step_from_apart() {
        let times = [1.0, 2.0, 3.0, 4.0];
        // the sound trails its note a little, or leads it when the note slides in; 3.2 has no note
        assert_eq!(notes_at(&[1.008, 1.95, 3.2], &times), 2);
        assert!(!apart(4, 3, Some(4.0), 5.0)); // one stray click in the sound
        assert!(apart(4, 2, Some(4.0), 5.0));
        assert!(apart(0, 0, Some(6.0), 5.0)); // the tab runs on after the sound has ended
    }

    #[test]
    fn only_sounding_guitars_and_basses_are_parts() {
        let guitar = json!({"instrumentId": 30, "tuning": [64, 59, 55, 50, 45, 40]});
        assert_eq!(fretted(&guitar), Some(Kind::Guitar));
        assert_eq!(fretted(&json!({"instrumentId": 1024, "tuning": []})), None);
        assert_eq!(
            fretted(
                &json!({"instrumentId": 30, "tuning": [64, 59, 55, 50, 45, 40], "isEmpty": true})
            ),
            None
        );
        assert_eq!(
            fretted(&json!({"instrumentId": 16, "tuning": [64, 59, 55, 50]})),
            None
        );
    }
}
