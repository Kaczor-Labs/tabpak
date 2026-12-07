//! The feedpak file: a zip with a YAML manifest that indexes the charts, the audio and the cover. Also reads
//! back the few manifest lines the song list shows.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
pub use zip::CompressionMethod;

use crate::domain::Kind;

pub const VERSION: &str = "1.19.0";
/// The beat grid's file in the pack.
pub const TIMELINE: &str = "song_timeline.json";

/// What a feedpak's manifest lists.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration: f64,
    pub transcriber: String,
    pub arrangements: Vec<Arrangement>,
    pub stems: Vec<Stem>,
    /// The cover's file in the pack.
    pub cover: Option<String>,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Arrangement {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub file: String,
    pub tuning: Vec<i64>,
    pub capo: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stem {
    pub id: String,
    pub file: String,
    pub default: bool,
    pub name: Option<String>,
}

/// Where the song came from.
#[derive(Clone, Debug, PartialEq)]
pub enum Provenance {
    Songsterr {
        song_id: Option<u64>,
        revision_id: Option<i64>,
        video_id: String,
        /// "youtube", "songsterr" or "file".
        audio: String,
    },
    Score {
        score_id: String,
    },
}

impl Manifest {
    pub fn to_yaml(&self) -> String {
        let mut fields = Map::new();
        fields.insert("feedpak_version".into(), json!(VERSION));
        fields.insert("title".into(), json!(self.title));
        fields.insert("artist".into(), json!(self.artist));
        if let Some(album) = &self.album {
            fields.insert("album".into(), json!(album));
        }
        fields.insert("duration".into(), json!(self.duration));
        fields.insert(
            "authors".into(),
            json!([{"name": self.transcriber, "role": "transcriber"}]),
        );
        let arrangements = self.arrangements.iter().map(|a| {
            json!({"id": a.id, "name": a.name, "type": a.kind.label(), "file": a.file, "tuning": a.tuning, "capo": a.capo})
        });
        fields.insert("arrangements".into(), arrangements.collect());
        let stems = self.stems.iter().map(|s| {
            let mut stem = json!({"id": s.id, "file": s.file, "default": s.default});
            if let Some(name) = &s.name {
                stem["name"] = json!(name);
            }
            stem
        });
        fields.insert("stems".into(), stems.collect());
        fields.insert("song_timeline".into(), json!(TIMELINE));
        if let Some(cover) = &self.cover {
            fields.insert("cover".into(), json!(cover));
        }
        let (key, block) = match &self.provenance {
            Provenance::Score { score_id } => ("tabpak", json!({"score_id": score_id})),
            Provenance::Songsterr {
                song_id,
                revision_id,
                video_id,
                audio,
            } => (
                "songsterr",
                json!({"song_id": song_id, "revision_id": revision_id, "video_id": video_id, "audio": audio}),
            ),
        };
        fields.insert(key.into(), block);
        yaml(&Value::Object(fields))
    }
}

/// The manifest as YAML: mappings, lists of mappings, scalars and short number lists are all it holds.
fn yaml(value: &Value) -> String {
    let mut out = String::new();
    write_yaml(value, 0, &mut out);
    out
}

fn scalar(v: &Value) -> String {
    match v {
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(scalar).collect::<Vec<_>>().join(", ")
        ),
        Value::String(s) => Value::String(s.clone()).to_string(),
        other => other.to_string(),
    }
}

fn nested(v: &Value) -> bool {
    v.is_object()
        || v.as_array()
            .is_some_and(|a| a.first().is_some_and(Value::is_object))
}

fn write_yaml(value: &Value, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                if nested(v) {
                    out.push_str(&format!("{pad}{key}:\n"));
                    write_yaml(v, indent + 1, out);
                } else {
                    out.push_str(&format!("{pad}{key}: {}\n", scalar(v)));
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                let mut body = String::new();
                write_yaml(item, indent + 1, &mut body);
                let mut lines = body.lines();
                if let Some(first) = lines.next() {
                    out.push_str(&format!("{pad}- {}\n", first.trim_start()));
                }
                for line in lines {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        other => out.push_str(&format!("{pad}{}\n", scalar(other))),
    }
}

/// A file name without the characters Finder and Windows refuse.
pub fn safe_name(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|c| !"\\/:*?\"<>|".contains(*c))
        .collect();
    let joined = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        "song".into()
    } else {
        joined
    }
}

type EntryWriter<'a> = Box<dyn FnOnce(&mut dyn Write) -> io::Result<()> + 'a>;

enum EntryData<'a> {
    Bytes(Vec<u8>),
    Writer(EntryWriter<'a>),
}

pub struct Entry<'a> {
    name: String,
    method: CompressionMethod,
    data: EntryData<'a>,
}

impl<'a> Entry<'a> {
    pub fn bytes(name: impl Into<String>, method: CompressionMethod, data: Vec<u8>) -> Self {
        Self {
            name: name.into(),
            method,
            data: EntryData::Bytes(data),
        }
    }

    pub fn writer(
        name: impl Into<String>,
        method: CompressionMethod,
        write: impl FnOnce(&mut dyn Write) -> io::Result<()> + 'a,
    ) -> Self {
        Self {
            name: name.into(),
            method,
            data: EntryData::Writer(Box::new(write)),
        }
    }
}

pub fn write_zip<'a>(
    dest: &Path,
    entries: impl IntoIterator<Item = Entry<'a>>,
) -> Result<(), String> {
    let dir = dest
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".feedpak-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut part = builder.tempfile_in(dir).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(part.as_file_mut());
    for entry in entries {
        let large = match &entry.data {
            EntryData::Bytes(data) => data.len() as u64 >= u32::MAX as u64,
            EntryData::Writer(_) => true,
        };
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(entry.method)
            .large_file(large);
        zip.start_file(entry.name, options)
            .map_err(|e| e.to_string())?;
        match entry.data {
            EntryData::Bytes(data) => zip.write_all(&data),
            EntryData::Writer(write) => write(&mut zip),
        }
        .map_err(|e| e.to_string())?;
    }
    zip.finish()
        .map_err(|e| e.to_string())?
        .sync_all()
        .map_err(|e| e.to_string())?;
    part.persist(dest).map_err(|e| e.error.to_string())?;
    Ok(())
}

/// A song already in the folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub parts: Vec<String>,
    pub seconds: f64,
    pub provenance: Option<Provenance>,
    pub cover: Option<Vec<u8>>,
    pub modified: std::time::SystemTime,
}

impl Saved {
    pub fn song_id(&self) -> Option<u64> {
        match &self.provenance {
            Some(Provenance::Songsterr { song_id, .. }) => *song_id,
            _ => None,
        }
    }

    /// Made with Songsterr's own sound instead of a recording.
    pub fn songsterr_sound(&self) -> bool {
        matches!(&self.provenance, Some(Provenance::Songsterr { audio, .. }) if audio == "songsterr")
    }
}

fn quoted(rest: &str) -> String {
    let rest = rest.trim();
    serde_json::from_str::<String>(rest)
        .unwrap_or_else(|_| rest.trim_matches(['"', '\'']).to_string())
}

/// The lines of a manifest the list needs. Reads the plain `key: value` form this app and quickRS's converter
/// write; anything else falls back to the file name.
pub fn read_saved(path: &Path) -> Option<Saved> {
    let mut zip = zip::ZipArchive::new(File::open(path).ok()?).ok()?;
    let mut text = String::new();
    zip.by_name("manifest.yaml")
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    let mut saved = Saved {
        path: path.to_path_buf(),
        title: path.file_stem()?.to_string_lossy().into_owned(),
        artist: String::new(),
        parts: Vec::new(),
        seconds: 0.0,
        provenance: None,
        cover: None,
        modified: std::fs::metadata(path)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH),
    };
    let (mut block, mut cover_path) = (String::new(), None);
    let mut origin: Option<(String, Vec<(String, String)>)> = None;
    for line in text.lines() {
        let top = !line.starts_with([' ', '-']);
        let Some((key, rest)) = line.trim_start_matches([' ', '-']).split_once(':') else {
            continue;
        };
        if top {
            block = key.to_string();
            if key == "songsterr" || key == "tabpak" {
                origin = Some((block.clone(), Vec::new()));
            }
            match key {
                "title" => saved.title = quoted(rest),
                "artist" => saved.artist = quoted(rest),
                "duration" => saved.seconds = rest.trim().parse().unwrap_or(0.0),
                "cover" => cover_path = Some(quoted(rest)),
                _ => {}
            }
        } else if block == "arrangements" && key == "name" {
            saved.parts.push(quoted(rest));
        } else if let Some((_, fields)) = origin.as_mut().filter(|(name, _)| *name == block) {
            fields.push((key.to_string(), rest.to_string()));
        }
    }
    saved.provenance = origin.map(|(name, fields)| {
        let field = |key: &str| {
            fields
                .iter()
                .find(|(k, _)| k == key)
                .map_or("", |(_, v)| v.as_str())
        };
        if name == "tabpak" {
            Provenance::Score {
                score_id: quoted(field("score_id")),
            }
        } else {
            Provenance::Songsterr {
                song_id: field("song_id").trim().parse().ok(),
                revision_id: field("revision_id").trim().parse().ok(),
                video_id: quoted(field("video_id")),
                audio: quoted(field("audio")),
            }
        }
    });
    if let Some(name) = cover_path
        && let Ok(mut file) = zip.by_name(&name)
    {
        let mut data = Vec::new();
        if file.read_to_end(&mut data).is_ok() {
            saved.cover = Some(data);
        }
    }
    Some(saved)
}

/// Every feedpak in the folder, newest first.
pub fn list_saved(dir: &Path) -> Vec<Saved> {
    let mut found: Vec<Saved> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "feedpak") && p.is_file())
        .filter_map(|p| read_saved(&p))
        .collect();
    found.sort_by_key(|s| std::cmp::Reverse(s.modified));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_reads_as_yaml() {
        let manifest = json!({
            "title": "Zażółć \"gęślą\" jaźń",
            "duration": 12.5,
            "arrangements": [{"id": "bass", "name": "Electric Bass", "tuning": [-2, 0, 0, 0], "capo": 0}],
            "stems": [{"id": "full", "file": "stems/full.ogg", "default": true}],
            "songsterr": {"song_id": 403656, "video_id": "abc"},
        });
        let expected = "title: \"Zażółć \\\"gęślą\\\" jaźń\"\nduration: 12.5\narrangements:\n  - id: \"bass\"\n    name: \"Electric Bass\"\n    tuning: [-2, 0, 0, 0]\n    capo: 0\nstems:\n  - id: \"full\"\n    file: \"stems/full.ogg\"\n    default: true\nsongsterr:\n  song_id: 403656\n  video_id: \"abc\"\n";
        assert_eq!(yaml(&manifest), expected);
    }

    #[test]
    fn failed_entry_keeps_the_previous_pack_and_removes_its_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.feedpak");
        write_zip(
            &path,
            [Entry::bytes(
                "prior",
                zip::CompressionMethod::Stored,
                b"previous pack".to_vec(),
            )],
        )
        .unwrap();
        let previous = std::fs::read(&path).unwrap();
        let entry = Entry::writer("audio", zip::CompressionMethod::Stored, |out| {
            out.write_all(b"first half")?;
            Err(std::io::Error::other("entry interrupted"))
        });
        assert_eq!(write_zip(&path, [entry]).unwrap_err(), "entry interrupted");
        assert_eq!(std::fs::read(&path).unwrap(), previous);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_written_pack_reads_back_for_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let arrangement = |id: &str, name: &str, kind| Arrangement {
            id: id.into(),
            name: name.into(),
            kind,
            file: format!("arrangements/{id}.json"),
            tuning: vec![0; 4],
            capo: 0,
        };
        let provenance = Provenance::Songsterr {
            song_id: Some(42),
            revision_id: Some(7),
            video_id: "abcXYZ01234".into(),
            audio: "songsterr".into(),
        };
        let manifest = Manifest {
            title: "Song: one".into(),
            artist: "Artist".into(),
            album: None,
            duration: 61.0,
            transcriber: "Someone".into(),
            arrangements: vec![
                arrangement("bass", "Electric Bass", Kind::Bass),
                arrangement("lead", "Lead", Kind::Guitar),
            ],
            stems: Vec::new(),
            cover: Some("cover.jpg".into()),
            provenance: provenance.clone(),
        };
        let path = dir.path().join("Artist - Song one.feedpak");
        write_zip(
            &path,
            [
                Entry::bytes(
                    "manifest.yaml",
                    CompressionMethod::Deflated,
                    manifest.to_yaml().into_bytes(),
                ),
                Entry::bytes("cover.jpg", CompressionMethod::Stored, vec![1, 2, 3]),
            ],
        )
        .unwrap();
        let saved = &list_saved(dir.path())[0];
        assert_eq!(
            (saved.title.as_str(), saved.artist.as_str(), saved.seconds),
            ("Song: one", "Artist", 61.0)
        );
        assert_eq!(saved.parts, vec!["Electric Bass", "Lead"]);
        assert_eq!(saved.provenance, Some(provenance));
        assert_eq!(
            (
                saved.song_id(),
                saved.songsterr_sound(),
                saved.cover.clone()
            ),
            (Some(42), true, Some(vec![1, 2, 3]))
        );
    }

    #[test]
    fn file_names_lose_what_finder_refuses() {
        assert_eq!(
            safe_name("AC/DC:  Back  in \"Black\"?"),
            "ACDC Back in Black"
        );
        assert_eq!(safe_name("///"), "song");
    }
}
