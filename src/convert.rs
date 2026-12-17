//! A song to a feedpak: fetch the audio, place the notes on it, write the file.

use std::fmt::Display;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use serde_json::Value;

use crate::audio::{self, DownloadError, stems::MixError};
use crate::chart::{self, Chart};
use crate::cover;
use crate::domain::{Kind, Offset, TabTrack, Video, VideoId};
use crate::error::Error;
use crate::feedpak::{
    self, Arrangement,
    CompressionMethod::{Deflated, Stored},
    Entry, Manifest, Provenance, Stem,
};
use crate::host;
use crate::http::Transport;
use crate::song::{Part, PlannedStem, Song, SongOrigin};
use crate::songsterr;

/// Where the song's audio comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The first synced YouTube video that downloads: the real recording.
    Recording,
    /// This YouTube video.
    Video(VideoId),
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
    /// Moves every note later (negative: earlier): for a file of the player's own that starts earlier or
    /// later than the video Songsterr synced.
    pub offset: Offset,
    /// Threads for Songsterr's stems; more than `host::MAX_STEM_WORKERS` count as that many.
    pub workers: NonZeroUsize,
}

impl Request {
    /// Convert these parts from this source into `out_dir`, with no offset and one stem thread.
    pub fn new(parts: Vec<usize>, source: Source, out_dir: PathBuf) -> Request {
        Request {
            parts,
            source,
            out_dir,
            offset: Offset::ZERO,
            workers: NonZeroUsize::MIN,
        }
    }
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
    /// Songsterr sound only: of the places where a part's sound starts after silence, how many have a note
    /// there, and how many places there are.
    pub in_step: Option<(usize, usize)>,
    /// One line for each part whose notes and Songsterr's sound are apart.
    pub out_of_step: Vec<String>,
    /// Things that went another way than asked: a video that was skipped, measures without sync.
    pub notes: Vec<String>,
}

impl Done {
    /// Everything the player should know, the parts out of step first.
    pub fn warnings(&self) -> impl Iterator<Item = &String> {
        self.out_of_step.iter().chain(&self.notes)
    }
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

fn stem_download_error(error: impl Display) -> Error {
    Error::new(
        format!("Songsterr's sound didn't download ({error})."),
        "Try again, or use the recording.",
    )
}

/// Download Songsterr's sound for every sounding track on up to `workers` threads. A part's own stem must
/// download, and once one fails no other download starts; another stem may fail.
fn songsterr_stems(
    song: &Song,
    net: &dyn Transport,
    workers: NonZeroUsize,
    report: &mut dyn FnMut(f32),
) -> Result<Vec<(usize, Vec<u8>)>, Error> {
    let SongOrigin::Songsterr {
        id,
        revision: Some(revision),
        synth: Some(hash),
        sounding,
        ..
    } = &song.origin
    else {
        return Err(Error::new(
            "Songsterr has no sound of its own for this tab.",
            "Use the recording instead.",
        ));
    };
    let total = sounding.len();
    let lanes = workers.get().min(host::MAX_STEM_WORKERS);
    let failed = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        for lane in 0..lanes {
            let (tx, failed) = (tx.clone(), &failed);
            scope.spawn(move || {
                for &track in sounding.iter().skip(lane).step_by(lanes) {
                    if failed.load(Ordering::Relaxed) {
                        break;
                    }
                    let data = net.get(&songsterr::stem_url(*id, *revision, hash, track));
                    if data.is_err() && song.has_part(track) {
                        failed.store(true, Ordering::Relaxed);
                    }
                    if tx.send((track, data)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut stems = Vec::new();
        for (done, (track, data)) in rx.iter().enumerate() {
            report((done + 1) as f32 / total.max(1) as f32);
            match data {
                Ok(data) => stems.push((track, data)),
                Err(e) if song.has_part(track) => return Err(stem_download_error(e)),
                Err(_) => {}
            }
        }
        Ok(stems)
    })
}

fn json_bytes(value: &Value) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(value).map_err(|e| Error::new(format!("The charts didn't write ({e})."), ""))
}

fn mix_error(error: MixError) -> Error {
    match error {
        MixError::Decode(error) => Error::new(
            format!("Songsterr's sound didn't decode ({error})."),
            "Try again, or use the recording.",
        ),
        MixError::Rates(rates) => {
            let rates = rates
                .iter()
                .map(|rate| format!("{rate} Hz"))
                .collect::<Vec<_>>()
                .join(", ");
            Error::new(
                format!("Songsterr's stems use different sample rates ({rates})."),
                "Use the recording instead.",
            )
        }
        MixError::Empty => Error::new(
            "Songsterr's sound came back empty.",
            "Try again, or use the recording.",
        ),
        MixError::Encode(error) => Error::new(format!("The audio didn't encode ({error})."), ""),
        MixError::Write(error) => Error::new(
            format!("Couldn't save the audio ({error})."),
            "Check the free space and try again.",
        ),
    }
}

/// Convert the picked parts and write the feedpak. `report` gets each step and how far it is (0 to 1, or
/// negative when there is no telling).
pub fn convert(
    song: &Song,
    req: &Request,
    net: &dyn Transport,
    report: &mut dyn FnMut(Step, f32),
) -> Result<Done, Error> {
    let local = matches!(song.origin, SongOrigin::LocalScore { .. });
    if local && !matches!(req.source, Source::File(_)) {
        return Err(Error::new(
            "A local score needs its own audio file.",
            "Use --audio <file>.",
        ));
    }
    let picked: Vec<&Part> = song
        .parts
        .iter()
        .filter(|p| req.parts.contains(&p.index))
        .collect();
    if picked.is_empty() {
        return Err(Error::new("Pick at least one part.", ""));
    }
    let nominal = song.timing.nominal();
    let mut notes = Vec::new();
    let scratch = tempfile::tempdir()
        .map_err(|e| Error::new(format!("Couldn't make a working folder ({e})."), ""))?;

    // 1. the audio
    report(Step::Audio, 0.0);
    let mut video: Option<Video> = None;
    let mut stems = Vec::new();
    let mut recording = None;
    let (label, kind) = match &req.source {
        Source::Songsterr => {
            stems = songsterr_stems(song, net, req.workers, &mut |f| report(Step::Audio, f))?;
            ("Songsterr sound".to_string(), "songsterr")
        }
        Source::File(path) => {
            recording = Some(audio::prepare_for_pack(path, scratch.path()).map_err(|e| {
                Error::new(
                    format!("That audio file didn't open: {e}."),
                    "Pick an MP3, M4A, FLAC, WAV or OGG file.",
                )
            })?);
            video = song.primary_videos().into_iter().next();
            ("your file".to_string(), "file")
        }
        Source::Recording | Source::Video(_) => {
            let wanted = match &req.source {
                Source::Video(id) => Some(id),
                _ => None,
            };
            for v in song.candidates(wanted) {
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
                    Err(DownloadError::ToolMissing(e)) => return Err(e),
                    Err(DownloadError::Failed(e)) => {
                        notes.push(format!("Video {} skipped: {e}", v.id))
                    }
                }
            }
            let Some(v) = &video else {
                let why = if song.videos().is_empty() {
                    "Songsterr has no video synced to this tab"
                } else {
                    "None of this song's videos downloaded"
                };
                return Err(Error::new(
                    format!("{why}."),
                    "Use Songsterr's sound or your own audio file instead.",
                ));
            };
            (format!("YouTube {}", v.id), "youtube")
        }
    };
    let points: &[f64] = match (&video, &song.origin) {
        (Some(v), _) => &v.points,
        (None, SongOrigin::LocalScore { sync, .. }) => sync.as_deref().unwrap_or_default(),
        (None, SongOrigin::Songsterr { .. }) => &[],
    };

    // 2. the notes on the audio
    report(Step::Sync, -1.0);
    let (mut starts, unsynced) = chart::slot_times(&nominal, points);
    if unsynced > 0 {
        notes.push(format!(
            "{unsynced} of {} measures have no sync point; they follow the tab's tempo.",
            song.measures
        ));
    }
    if local && points.is_empty() {
        notes.push(
            "The score has no sync times. The notes follow its tempo from the start of the file."
                .into(),
        );
    } else if !local && points.is_empty() && req.source != Source::Songsterr {
        notes.push("Songsterr has no sync for this audio: the notes follow the tab's tempo from the start of the file.".into());
    } else if video.is_some() && matches!(req.source, Source::File(_)) && req.offset == Offset::ZERO
    {
        notes.push("The notes follow Songsterr's sync for the song's video. If your file starts earlier or later, convert again with an offset.".into());
    }
    let offset = req.offset.seconds();
    starts.iter_mut().for_each(|t| *t += offset);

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
    let (mut arrangements, mut done_parts, mut part_stems) = (Vec::new(), Vec::new(), Vec::new());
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
        arrangements.push(Arrangement {
            id: id.clone(),
            name: part.name.clone(),
            kind: part.kind,
            file: path.clone(),
            tuning: chart.tuning.clone(),
            capo: chart.capo,
        });
        files.push(Entry::bytes(path, Deflated, json_bytes(&chart.to_json())?));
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
        feedpak::TIMELINE,
        Deflated,
        json_bytes(&chart::timeline(&song.timing.slots, &starts, sections))?,
    ));

    // stems: the recording alone, or each picked part, the rest of the band, and the whole mix
    let (mut in_step, mut out_of_step) = (None::<(usize, usize)>, Vec::new());
    let mut stem_list = Vec::new();
    let seconds = if let Some(audio) = recording {
        let name = "stems/full.ogg";
        stem_list.push(Stem {
            id: "full".into(),
            file: name.into(),
            default: true,
            name: None,
        });
        files.push(Entry::writer(name, Stored, move |out| {
            std::io::copy(&mut audio.file.reopen()?, out)?;
            Ok(())
        }));
        audio.seconds
    } else {
        let picked: Vec<_> = part_stems.iter().map(|(index, ..)| *index).collect();
        let mut mix = audio::stems::mix(
            stems,
            |index| song.has_part(index),
            &picked,
            scratch.path(),
            req.workers,
        )
        .map_err(mix_error)?;
        let mut add_stem = |id: &str, name: &str, default: bool, mut data: std::fs::File| {
            let path = format!("stems/{id}.ogg");
            stem_list.push(Stem {
                id: id.into(),
                file: path.clone(),
                default,
                name: Some(name.into()),
            });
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
            let places: Vec<f64> = audio.starts.into_iter().map(|t| t + offset).collect();
            let hits = notes_at(&places, times);
            if apart(
                places.len(),
                hits,
                times.last().copied(),
                audio.last_sound + offset,
            ) {
                let found = if places.len() > hits {
                    format!("notes line up at {hits} of {} checked places", places.len())
                } else {
                    "its last note comes after the sound ends".to_string()
                };
                out_of_step.push(format!("{name} is out of step with Songsterr's sound: {found}. Use the recording for this song."));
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
            add_stem("backing", PlannedStem::BACKING_NAME, true, backing);
        }
        add_stem("full", PlannedStem::FULL_NAME, false, mix.full);
        mix.seconds
    };

    let mut cover_ids: Vec<VideoId> = video.iter().map(|v| v.id.clone()).collect();
    cover_ids.extend(song.primary_videos().into_iter().map(|v| v.id));
    let cover = cover::fetch(&cover_ids, net);
    let manifest = Manifest {
        title: song.title.clone(),
        artist: song.artist.clone(),
        album: (req.source == Source::Songsterr).then(|| "Songsterr sound".to_string()),
        duration: (seconds * 1000.0).round() / 1000.0,
        transcriber: song.transcriber.clone(),
        arrangements,
        stems: stem_list,
        cover: cover.is_some().then(|| "cover.jpg".to_string()),
        provenance: match &song.origin {
            SongOrigin::LocalScore { id, .. } => Provenance::Score {
                score_id: id.clone(),
            },
            SongOrigin::Songsterr { id, revision, .. } => Provenance::Songsterr {
                song_id: Some(*id),
                revision_id: *revision,
                video_id: video.as_ref().map(|v| v.id.to_string()).unwrap_or_default(),
                audio: kind.to_string(),
            },
        },
    };
    if let Some(cover) = cover {
        files.push(Entry::bytes("cover.jpg", Stored, cover));
    }
    files.insert(
        0,
        Entry::bytes("manifest.yaml", Deflated, manifest.to_yaml().into_bytes()),
    );

    std::fs::create_dir_all(&req.out_dir).map_err(|e| {
        Error::new(
            format!("Couldn't make the songs folder ({e})."),
            "Pick another folder.",
        )
    })?;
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
        Error::new(
            format!("Couldn't write the song file ({e})."),
            "Check the songs folder and try again.",
        )
    })?;
    report(Step::Pack, 1.0);
    Ok(Done {
        path,
        parts: done_parts,
        seconds,
        audio: label,
        points: points.len(),
        measures: song.measures,
        in_step,
        out_of_step,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Pcm;
    use crate::http::HttpError;
    use crate::song::song_from;
    use serde_json::json;
    use std::io::Read;
    use std::path::Path;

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
    ) -> Result<Done, Error> {
        let reference_dir = tempfile::tempdir().unwrap();
        let reference = stem_fixture_with(reference_dir.path(), stems, picked.clone(), offset, 1);
        let parallel = stem_fixture_with(dir, stems, picked, offset, 4);
        match (&reference, &parallel) {
            (Ok(a), Ok(b)) => assert_stem_parity(&a.path, &b.path),
            (Err(a), Err(b)) => assert_eq!(a, b),
            (a, b) => panic!("worker count changed the result: {a:?}, {b:?}"),
        }
        parallel
    }

    /// The fixture song with `tracks` tracks listed: parts 0 and 1, the rest keys.
    fn fixture_song(tracks: usize) -> Song {
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/fixtures/song.json")).unwrap();
        let mut meta = fixture["meta"].clone();
        let listed = meta["tracks"].as_array_mut().unwrap();
        listed.resize(tracks, json!({"instrumentId": 0}));
        song_from(
            &meta,
            fixture["tracks"].as_array().unwrap().clone(),
            Vec::new(),
        )
        .unwrap()
    }

    /// The track a stem address names.
    fn stem_track(url: &str) -> usize {
        url.rsplit('/')
            .next()
            .unwrap()
            .strip_suffix(".opus")
            .unwrap()
            .parse()
            .unwrap()
    }

    /// Convert the fixture song with these stems as Songsterr's sound.
    fn stem_fixture_with(
        dir: &Path,
        stems: &[Result<Vec<u8>, String>],
        picked: Vec<usize>,
        offset: f64,
        workers: usize,
    ) -> Result<Done, Error> {
        let song = fixture_song(stems.len());
        let mut req = Request::new(picked, Source::Songsterr, dir.into());
        req.offset = Offset::from_seconds(offset).unwrap();
        req.workers = NonZeroUsize::new(workers).unwrap();
        let net = |url: &str| -> Result<Vec<u8>, HttpError> {
            stems[stem_track(url)].clone().map_err(HttpError::Failed)
        };
        convert(&song, &req, &net, &mut |_, _| {})
    }

    #[test]
    fn stem_downloads_take_the_workers_asked_for_and_stop_when_a_part_fails() {
        let song = fixture_song(8);
        let asked = std::sync::Mutex::new(Vec::new());
        let net = |url: &str| -> Result<Vec<u8>, HttpError> {
            let track = stem_track(url);
            asked.lock().unwrap().push(track);
            if track == 0 {
                Err(HttpError::Failed("synthetic fetch failure".into()))
            } else {
                Ok(Vec::new())
            }
        };
        let error = songsterr_stems(&song, &net, NonZeroUsize::MIN, &mut |_| {}).unwrap_err();
        assert!(error.summary.contains("didn't download"), "{error}");
        // one worker: part 0's stem fails first, and no other download starts after it
        assert_eq!(*asked.lock().unwrap(), [0]);
    }

    fn damaged_opus() -> Vec<u8> {
        use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};

        let input = include_bytes!("../tests/fixtures/0.opus");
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

    fn assert_stem_failure(cause: &str) {
        let dir = tempfile::tempdir().unwrap();
        let sibling = dir.path().join("keep.tmp");
        std::fs::write(&sibling, b"other job").unwrap();
        let source = include_bytes!("../tests/fixtures/0.opus").to_vec();
        let mut stems = vec![Ok(source); 3];
        let pack = stem_fixture_with(dir.path(), &stems, vec![0, 1], 0.0, 2)
            .unwrap()
            .path;
        let previous = std::fs::read(&pack).unwrap();
        stems[1] = Ok(damaged_opus());
        let started = std::time::Instant::now();
        let error = stem_fixture_with(dir.path(), &stems, vec![0, 1], 0.0, 2)
            .unwrap_err()
            .to_string();
        assert!(error.contains(cause), "{error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert_eq!(std::fs::read(&pack).unwrap(), previous);
        assert_eq!(std::fs::read(&sibling).unwrap(), b"other job");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn parallel_stems_report_midstream_decoder_error() {
        assert_stem_failure(
            "Songsterr's sound didn't decode (malformed stream: opus: packet shorter than its framing requires)",
        );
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
        let error = stem_fixture(dir.path(), &stems, vec![0], 0.0)
            .unwrap_err()
            .to_string();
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
            assert!(
                done.out_of_step.is_empty(),
                "offset {offset}: {:?}",
                done.out_of_step
            );
        }
    }

    #[test]
    fn failed_listed_stem_is_fatal_even_unpicked_and_other_failures_are_ignored() {
        let valid = Ok(wav(8000, &[vec![0.5; 8000]]));
        for (failure, cause) in [
            (
                Err("synthetic fetch failure".into()),
                "sound didn't download",
            ),
            (Ok(b"invalid audio".to_vec()), "sound didn't decode"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let stems = [valid.clone(), failure.clone()];
            for picked in [vec![0], vec![0, 1]] {
                let error = stem_fixture(dir.path(), &stems, picked, 0.0)
                    .unwrap_err()
                    .to_string();
                assert!(error.contains(cause), "{error}");
            }
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
            let stems = [valid.clone(), valid.clone(), failure];
            let done = stem_fixture(dir.path(), &stems, vec![0, 1], 0.0).unwrap();
            let zip = zip::ZipArchive::new(std::fs::File::open(done.path).unwrap()).unwrap();
            assert!(zip.index_for_name("stems/backing.ogg").is_none());
        }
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
}
