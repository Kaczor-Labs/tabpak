//! The same conversion from a terminal: `tabpak info <link>` and `tabpak convert <link>`.

use std::path::PathBuf;

use crate::convert::{self, Request, Source, Step};
use crate::domain::{Kind, Offset, VideoId, clock};
use crate::error::Error;
use crate::host;
use crate::http::{Http, Transport};
use crate::song::{self, SongInput};
use crate::songsterr;

pub const USAGE: &str = "\
tabpak-desktop               open the window
tabpak info <link or id>     list the song's parts
tabpak search <words>        find songs on Songsterr
tabpak convert <link or id>  write the feedpak
tabpak convert <score.json> --audio <file>   convert without the network
    --only bass|guitar|all   convert these parts (default: bass for a bass tab's link, else all)
                            if repeated, the last --only wins; a tab with no such part converts every part
    --audio recording|songsterr|<file>   where the sound comes from (default: recording)
    --video <YouTube id>     take the recording and its sync from this video
                            --audio and --video both pick the sound: the later one wins
    --out <folder>           where the file goes (default: ~/quickRS-songs)
    --offset <seconds>       move every note by a finite number of seconds (negative: earlier)
TABPAK_STEM_WORKERS=1        download and mix Songsterr's stems on one thread (default: one a core, at most 4)";

const OFFSET_ERROR: &str = "--offset takes finite seconds, like -0.03";

fn usage(text: impl Into<String>) -> Error {
    Error::new(text, "")
}

/// Run a command line: print what it says, or the error and exit with 1.
pub fn main(args: &[String]) {
    match run(args, &Http) {
        Ok(text) => println!("{text}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// Run a command; the text to print, or the error.
pub fn run(args: &[String], net: &dyn Transport) -> Result<String, Error> {
    let mut out = Vec::new();
    match args.first().map(String::as_str) {
        Some("search") => {
            for hit in songsterr::search(&args[1..].join(" "), net)? {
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
            let input = SongInput::parse(args.get(1).ok_or_else(|| usage(USAGE))?)?;
            let song = song::load(&input, net)?;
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
            for v in song.videos() {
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
            let link = args.get(1).ok_or_else(|| usage(USAGE))?;
            let mut only = None;
            let mut req = Request::new(Vec::new(), Source::Recording, host::default_songs_dir());
            req.workers = host::stem_workers();
            let mut rest = args[2..].iter();
            while let Some(flag) = rest.next() {
                let mut value = || {
                    rest.next()
                        .ok_or_else(|| usage(format!("{flag} needs a value\n\n{USAGE}")))
                };
                match flag.as_str() {
                    "--only" => {
                        only = Some(match value()?.as_str() {
                            "bass" => Some(Kind::Bass),
                            "guitar" => Some(Kind::Guitar),
                            "all" => None,
                            other => {
                                return Err(usage(format!(
                                    "--only takes bass, guitar or all, not {other}"
                                )));
                            }
                        })
                    }
                    "--audio" => {
                        req.source = match value()?.as_str() {
                            "recording" => Source::Recording,
                            "songsterr" => Source::Songsterr,
                            file => Source::File(PathBuf::from(file)),
                        }
                    }
                    "--video" => req.source = Source::Video(VideoId::parse(value()?)?),
                    "--out" => req.out_dir = PathBuf::from(value()?),
                    "--offset" => {
                        req.offset =
                            Offset::parse_seconds(value()?).ok_or_else(|| usage(OFFSET_ERROR))?
                    }
                    other => return Err(usage(format!("unknown option {other}\n\n{USAGE}"))),
                }
            }
            let input = SongInput::parse(link)?;
            // a bass link converts the bass parts; any other link, every part
            let named = match input {
                SongInput::Songsterr {
                    kind: Some(Kind::Bass),
                    ..
                } => Some(Kind::Bass),
                _ => None,
            };
            let song = song::load(&input, net)?;
            req.parts = song.parts_of(only.unwrap_or(named));
            eprintln!("{} - {}", song.artist, song.title);
            let mut last = (Step::Audio, -1i32);
            let done = convert::convert(&song, &req, net, &mut |step, fraction| {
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
            for warning in done.warnings() {
                eprintln!("  {warning}");
            }
            out.push(done.path.display().to_string());
        }
        Some("help" | "--help" | "-h") => out.push(USAGE.into()),
        _ => return Err(usage(USAGE)),
    }
    Ok(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::USAGE;
    use crate::http::HttpError;

    #[test]
    fn help_prints_the_commands_and_is_no_error() {
        let net = |url: &str| -> Result<Vec<u8>, HttpError> { panic!("unexpected request: {url}") };
        for word in ["help", "--help", "-h"] {
            assert_eq!(super::run(&[word.into()], &net), Ok(USAGE.into()));
        }
        assert!(super::run(&["hlep".into()], &net).is_err());
    }

    #[test]
    fn convert_refuses_a_bad_video_id_before_any_request() {
        let args = ["convert", "1", "--video", "abc/XYZ0123"].map(String::from);
        let net = |url: &str| -> Result<Vec<u8>, HttpError> { panic!("unexpected request: {url}") };
        let error = super::run(&args, &net).unwrap_err().to_string();
        assert!(error.contains("YouTube video ID"), "{error}");
    }
}
