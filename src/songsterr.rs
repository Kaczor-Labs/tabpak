//! Songsterr's public endpoints and what their JSON means: search, a song's listing and tracks, the videos
//! synced to it with one time per played measure, and its own sound.

use serde_json::Value;

use crate::domain::{Kind, Video, VideoId, has_chartable_tuning};
use crate::error::Error;
use crate::http::{HttpError, Transport};

const API: &str = "https://www.songsterr.com/api";
const TAB_CDN: &str = "https://dqsljvtekg760.cloudfront.net";
const SOUND_CDN: &str = "https://audio4-1.songsterr.com";

/// Songsterr didn't answer: the one way tabpak says so.
pub fn unreachable(why: impl std::fmt::Display) -> Error {
    Error::new(
        format!("Songsterr didn't answer ({why})."),
        "Check the connection and try again.",
    )
}

/// A failed request for a song, as the player reads it.
pub(crate) fn load_error(error: HttpError) -> Error {
    match error {
        HttpError::NotFound => Error::new(
            "Songsterr has no tab at this link.",
            "Check the link and try again.",
        ),
        HttpError::Forbidden => Error::new(
            "Songsterr denied access (403).",
            "Open the tab on Songsterr to check access.",
        ),
        other => unreachable(other),
    }
}

fn get_json(
    net: &dyn Transport,
    url: &str,
    failed: fn(HttpError) -> Error,
) -> Result<Value, Error> {
    serde_json::from_slice(&net.get(url).map_err(failed)?).map_err(unreachable)
}

/// The song id in a Songsterr link (`...-tab-s403656`, `...-s403656t4`) or a bare number.
pub fn song_id_of(text: &str) -> Option<u64> {
    let t = text.trim();
    if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
        return t.parse().ok();
    }
    if !t.contains("songsterr.com") {
        return None;
    }
    let path = t
        .split(['?', '#'])
        .next()
        .unwrap_or(t)
        .trim_end_matches('/');
    let tail = &path[path.rfind("-s")? + 2..];
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    let rest = &tail[digits.len()..];
    let track_suffix =
        rest.is_empty() || (rest.starts_with('t') && rest[1..].bytes().all(|b| b.is_ascii_digit()));
    if digits.is_empty() || !track_suffix {
        return None;
    }
    digits.parse().ok()
}

/// The instrument a link names (`...-bass-tab-s403656`). A plain tab link counts as a guitar one.
pub fn instrument_in_link(text: &str) -> Option<Kind> {
    let t = text.to_lowercase();
    if t.contains("-bass-tab-") {
        Some(Kind::Bass)
    } else if t.contains("-guitar-tab-") || t.contains("-tab-s") {
        Some(Kind::Guitar)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub song_id: u64,
    pub artist: String,
    pub title: String,
    pub has_bass: bool,
    pub has_guitar: bool,
}

pub fn search(pattern: &str, net: &dyn Transport) -> Result<Vec<SearchHit>, Error> {
    let mut query = String::new();
    for b in pattern.trim().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                query.push(b as char)
            }
            _ => query.push_str(&format!("%{b:02X}")),
        }
    }
    let found = get_json(
        net,
        &format!("{API}/songs?size=12&pattern={query}"),
        unreachable,
    )?;
    let empty = Vec::new();
    Ok(found
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .filter_map(|s| {
            let kinds: Vec<Option<Kind>> = s["tracks"]
                .as_array()?
                .iter()
                .map(|t| Kind::of_program(t["instrumentId"].as_i64().unwrap_or(-1)))
                .collect();
            Some(SearchHit {
                song_id: s["songId"].as_u64()?,
                artist: s["artist"].as_str()?.to_string(),
                title: s["title"].as_str()?.to_string(),
                has_bass: kinds.contains(&Some(Kind::Bass)),
                has_guitar: kinds.contains(&Some(Kind::Guitar)),
            })
        })
        .filter(|h| h.has_bass || h.has_guitar)
        .collect())
}

/// A song's listing: its name, its tracks and its own sound.
pub(crate) struct Meta {
    pub revision: Option<i64>,
    pub title: String,
    pub artist: String,
    pub transcriber: String,
    pub tracks: Vec<Listed>,
    /// The hash of Songsterr's own sound, when it has one.
    pub synth: Option<String>,
}

/// A track in a song's listing.
pub(crate) struct Listed {
    pub name: String,
    pub instrument: String,
    /// Set when tabpak can chart the track.
    pub kind: Option<Kind>,
    /// Songsterr's own sound has a stem for the track.
    pub sounding: bool,
}

impl Meta {
    pub(crate) fn parse(meta: &Value) -> Meta {
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        Meta {
            revision: meta["revisionId"].as_i64(),
            title: meta["title"].as_str().unwrap_or("Untitled").to_string(),
            artist: meta["artist"]
                .as_str()
                .unwrap_or("Unknown artist")
                .to_string(),
            transcriber: meta["author"]["name"]
                .as_str()
                .unwrap_or("Songsterr")
                .to_string(),
            tracks: meta["tracks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| Listed {
                    name: text(&t["name"]),
                    instrument: text(&t["instrument"]),
                    kind: Kind::of_track(t).filter(|_| has_chartable_tuning(t)),
                    sounding: !t["isEmpty"].as_bool().unwrap_or(false),
                })
                .collect(),
            synth: meta["audios"]["current"]["hash"]
                .as_str()
                .or(meta["audioV4"].as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }
}

pub(crate) fn meta(song_id: u64, net: &dyn Transport) -> Result<Value, Error> {
    get_json(net, &format!("{API}/meta/{song_id}"), load_error)
}

/// One track's notes.
pub(crate) fn track(meta: &Value, index: usize, net: &dyn Transport) -> Result<Value, Error> {
    let (song, rev, image) = (
        &meta["songId"],
        &meta["revisionId"],
        meta["image"].as_str().unwrap_or(""),
    );
    get_json(
        net,
        &format!("{TAB_CDN}/{song}/{rev}/{image}/{index}.json"),
        load_error,
    )
}

/// The videos Songsterr has synced to this revision, as it lists them: none when it has no list.
pub(crate) fn video_list(meta: &Value, net: &dyn Transport) -> Result<Vec<Value>, Error> {
    let (song, rev) = (&meta["songId"], &meta["revisionId"]);
    let body = match net.get(&format!("{API}/video-points/{song}/{rev}/list")) {
        Err(HttpError::NotFound) => return Ok(Vec::new()),
        other => other.map_err(unreachable)?,
    };
    let list: Value = serde_json::from_slice(&body).map_err(unreachable)?;
    Ok(list.as_array().cloned().unwrap_or_default())
}

/// The finished videos of a list, with a usable ID.
pub(crate) fn videos(list: &[Value]) -> Vec<Video> {
    list.iter()
        .filter(|v| v["status"].as_str().unwrap_or("done") == "done")
        .filter_map(|v| {
            Some(Video {
                id: VideoId::parse(v["videoId"].as_str()?).ok()?,
                feature: v["feature"].as_str().map(str::to_string),
                points: v["points"]
                    .as_array()
                    .map(|p| p.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// Where Songsterr keeps one track's stem of its own sound.
pub(crate) fn stem_url(song_id: u64, revision: i64, hash: &str, track: usize) -> String {
    format!("{SOUND_CDN}/{song_id}/{revision}/{hash}/100/s/{track}.opus")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_ids_from_links() {
        let link = "https://www.songsterr.com/a/wsa/popek-bollywodzka-produkcja-pakistanskie-disco-bass-tab-s403656";
        assert_eq!(song_id_of(link), Some(403656));
        assert_eq!(song_id_of(&format!("{link}t4")), Some(403656));
        assert_eq!(song_id_of(&format!(" {link}/?utm=1 ")), Some(403656));
        assert_eq!(song_id_of("27"), Some(27));
        assert_eq!(song_id_of("master of puppets"), None);
        assert_eq!(song_id_of("https://example.com/x-s12"), None);
        assert_eq!(
            song_id_of("https://www.songsterr.com/a/wsa/x-tab-s12abc"),
            None
        );
    }

    #[test]
    fn instrument_from_link() {
        assert_eq!(
            instrument_in_link("https://www.songsterr.com/a/wsa/x-bass-tab-s1"),
            Some(Kind::Bass)
        );
        assert_eq!(
            instrument_in_link("https://www.songsterr.com/a/wsa/x-tab-s1"),
            Some(Kind::Guitar)
        );
        assert_eq!(instrument_in_link("403656"), None);
    }

    #[test]
    fn failed_requests_say_what_to_do() {
        let text = |error| load_error(error).to_string();
        assert_eq!(
            text(HttpError::Forbidden),
            "Songsterr denied access (403). Open the tab on Songsterr to check access."
        );
        assert_eq!(
            text(HttpError::NotFound),
            "Songsterr has no tab at this link. Check the link and try again."
        );
        assert_eq!(
            text(HttpError::Status(500)),
            "Songsterr didn't answer (http status: 500). Check the connection and try again."
        );
    }
}
