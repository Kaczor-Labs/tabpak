//! What the window remembers between runs: the songs folder and the sound picked.

use std::path::PathBuf;

use serde_json::{Value, json};

use tabpak::convert::Source;
use tabpak::error::Error;
use tabpak::host;

/// Where the song's sound comes from, as the window offers it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SoundChoice {
    /// The real recording, from YouTube.
    #[default]
    Recording,
    /// Songsterr's own playback.
    Songsterr,
    /// The player's own audio file.
    File,
}

impl SoundChoice {
    const ALL: [SoundChoice; 3] = [
        SoundChoice::Recording,
        SoundChoice::Songsterr,
        SoundChoice::File,
    ];
    /// The choices' names, in the order of `ALL`.
    pub(super) const LABELS: [&'static str; 3] = ["Recording", "Songsterr sound", "My file"];

    pub(super) fn index(self) -> usize {
        self as usize
    }

    /// The choice at `index`, the last one past the end.
    pub(super) fn from_index(index: usize) -> SoundChoice {
        SoundChoice::ALL[index.min(SoundChoice::ALL.len() - 1)]
    }

    /// The sound to convert with: the player's file only once there is one.
    pub(super) fn source(self, file: Option<&PathBuf>) -> Option<Source> {
        match self {
            SoundChoice::Recording => Some(Source::Recording),
            SoundChoice::Songsterr => Some(Source::Songsterr),
            SoundChoice::File => file.cloned().map(Source::File),
        }
    }
}

/// What the window remembers between runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    pub songs_dir: PathBuf,
    pub sound: SoundChoice,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs {
            songs_dir: host::default_songs_dir(),
            sound: SoundChoice::default(),
        }
    }
}

fn prefs_file() -> Option<PathBuf> {
    Some(
        fastframe_dirs::Dirs::platform("", "", "Tabpak")?
            .config
            .join("prefs.json"),
    )
}

impl Prefs {
    pub fn load() -> Prefs {
        let saved: Option<Value> = prefs_file()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice(&b).ok());
        let mut prefs = Prefs::default();
        if let Some(saved) = saved {
            if let Some(dir) = saved["songs_dir"].as_str().filter(|d| !d.is_empty()) {
                prefs.songs_dir = PathBuf::from(dir);
            }
            prefs.sound = SoundChoice::from_index(saved["sound"].as_u64().unwrap_or(0) as usize);
        }
        prefs
    }

    /// Keep these settings for the next run.
    pub(super) fn save(&self) -> Result<(), Error> {
        let Some(file) = prefs_file() else {
            return Ok(());
        };
        let text =
            json!({"songs_dir": self.songs_dir.to_string_lossy(), "sound": self.sound.index()});
        fastframe_file::write(&file, serde_json::to_vec_pretty(&text).unwrap_or_default()).map_err(
            |e| {
                Error::new(
                    format!("Tabpak couldn't save its settings ({e})."),
                    "Check that its settings folder can be written to.",
                )
            },
        )
    }
}
