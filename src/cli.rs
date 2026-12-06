//! The same conversion from a terminal: `tabpak info <link>` and `tabpak convert <link>`.

use std::path::{Path, PathBuf};

use crate::convert::{self, Kind, Request, Source, Step};
use crate::songsterr;

pub const USAGE: &str = "\
tabpak-desktop               open the window
tabpak info <link or id>     list the song's parts
tabpak search <words>        find songs on Songsterr
tabpak convert <link or id>  write the feedpak
tabpak convert <score.json> --audio <file>   convert without the network
    --only bass|guitar|all   convert these parts (default: the kind the link names, else all)
                            if repeated, the last --only wins
    --audio recording|songsterr|<file>   where the sound comes from (default: recording)
    --video <YouTube id>     take the recording and its sync from this video
    --out <folder>           where the file goes (default: ~/quickRS-songs)
    --offset <seconds>       move every note by a finite number of seconds (negative: earlier)";

pub const OFFSET_ERROR: &str = "--offset takes finite seconds, like -0.03";

pub fn parse_offset(text: &str) -> Result<f64, &'static str> {
    text.parse::<f64>()
        .ok()
        .filter(|offset| offset.is_finite())
        .ok_or(OFFSET_ERROR)
}

fn song_of(
    text: &str,
    get: &(impl Fn(&str) -> Result<Vec<u8>, String> + Sync),
) -> Result<convert::Song, String> {
    let id = songsterr::song_id_of(text).ok_or("That isn't a Songsterr link or song number.")?;
    convert::load_song_with(id, get)
}

fn clock(seconds: f64) -> String {
    format!("{}:{:02}", seconds as u64 / 60, seconds as u64 % 60)
}

/// Run a command; the text to print, or the error.
pub fn run(args: &[String]) -> Result<String, String> {
    run_with(args, &songsterr::http_get)
}

/// Run a command with a supplied fetcher for song loads and conversions.
pub fn run_with(
    args: &[String],
    get: &(impl Fn(&str) -> Result<Vec<u8>, String> + Sync),
) -> Result<String, String> {
    let mut out = Vec::new();
    match args.first().map(String::as_str) {
        Some("search") => {
            for hit in songsterr::search(&args[1..].join(" "))? {
                let kinds = [
                    hit.has_guitar.then_some("guitar"),
                    hit.has_bass.then_some("bass"),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(", ");
                out.push(format!(
                    "{:>8}  {} - {}  ({kinds})",
                    hit.song_id, hit.artist, hit.title
                ));
            }
        }
        Some("info") => {
            let song = song_of(args.get(1).ok_or(USAGE)?, get)?;
            out.push(format!(
                "{} - {}  ({} measures, {} at the tab's tempo)",
                song.artist,
                song.title,
                song.measures,
                clock(song.seconds)
            ));
            for p in &song.parts {
                out.push(format!(
                    "  {:>2}  {:<6} {:<40} {:<14} {} notes",
                    p.index,
                    p.kind.label(),
                    p.name,
                    p.tuning_name,
                    p.notes
                ));
            }
            for v in &song.videos {
                out.push(format!(
                    "  video {}  {}  {} sync points",
                    v.id,
                    v.feature.as_deref().unwrap_or("main"),
                    v.points.len()
                ));
            }
            out.push(format!(
                "  Songsterr sound: {}",
                if song.has_songsterr_sound() {
                    "yes"
                } else {
                    "no"
                }
            ));
        }
        Some("convert") => {
            let link = args.get(1).ok_or(USAGE)?;
            let path = Path::new(link);
            let local = !link.contains("://")
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
            let mut kind = match (!local)
                .then(|| songsterr::instrument_in_link(link))
                .flatten()
            {
                Some("bass") => Some(Kind::Bass),
                _ => None,
            };
            let mut req = Request {
                parts: Vec::new(),
                source: Source::Recording,
                out_dir: convert::default_songs_dir(),
                offset: 0.0,
            };
            let mut rest = args[2..].iter();
            while let Some(flag) = rest.next() {
                let mut value = || {
                    rest.next()
                        .ok_or_else(|| format!("{flag} needs a value\n\n{USAGE}"))
                };
                match flag.as_str() {
                    "--only" => {
                        kind = match value()?.as_str() {
                            "bass" => Some(Kind::Bass),
                            "guitar" => Some(Kind::Guitar),
                            "all" => None,
                            other => {
                                return Err(format!(
                                    "--only takes bass, guitar or all, not {other}"
                                ));
                            }
                        }
                    }
                    "--audio" => {
                        req.source = match value()?.as_str() {
                            "recording" => Source::Recording,
                            "songsterr" => Source::Songsterr,
                            file => Source::File(PathBuf::from(file)),
                        }
                    }
                    "--video" => {
                        req.source =
                            Source::Video(crate::audio::validate_video_id(value()?)?.to_string())
                    }
                    "--out" => req.out_dir = PathBuf::from(value()?),
                    "--offset" => req.offset = parse_offset(value()?)?,
                    other => return Err(format!("unknown option {other}\n\n{USAGE}")),
                }
            }
            let song = if local {
                convert::load_score(path)?
            } else {
                song_of(link, get)?
            };
            req.parts = song.parts_of(kind);
            eprintln!("{} - {}", song.artist, song.title);
            let mut last = (Step::Audio, -1i32);
            let done = convert::convert_with(&song, &req, get, &mut |step, fraction| {
                let now = (step, (fraction * 10.0) as i32);
                if now != last {
                    last = now;
                    let name = match step {
                        Step::Audio => "audio",
                        Step::Sync => "sync",
                        Step::Pack => "pack",
                    };
                    if fraction >= 0.0 {
                        eprintln!("  {name} {:.0}%", fraction * 100.0)
                    } else {
                        eprintln!("  {name}")
                    }
                }
            })?;
            for (name, count) in &done.parts {
                eprintln!("  {name}: {count} notes and chords");
            }
            eprintln!(
                "  audio: {}, {}; {} sync points for {} measures",
                done.audio,
                clock(done.seconds),
                done.points,
                done.measures
            );
            if let Some((hits, places)) = done.in_step {
                eprintln!(
                    "  sync check: notes line up with the sound at {hits} of {places} places"
                );
            }
            for note in &done.notes {
                eprintln!("  {note}");
            }
            out.push(done.path.display().to_string());
        }
        _ => return Err(USAGE.into()),
    }
    Ok(out.join("\n"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn convert_refuses_a_bad_video_id_before_any_request() {
        let args = ["convert", "1", "--video", "abc/XYZ0123"].map(String::from);
        let get = |url: &str| -> Result<Vec<u8>, String> { panic!("unexpected request: {url}") };
        let error = super::run_with(&args, &get).unwrap_err();
        assert!(error.contains("YouTube video ID"), "{error}");
    }
}
