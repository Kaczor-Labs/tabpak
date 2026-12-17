//! quickRS on this computer: its settings file, the song folders it reads, its theme, and starting it.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use tabpak::error::Error;

/// quickRS's settings file on this computer, when quickRS has run here.
pub fn config() -> Option<PathBuf> {
    let dirs = fastframe_dirs::Dirs::platform("", "", "quickRS")?;
    let path = dirs.config.join("config.json");
    path.is_file().then_some(path)
}

fn settings() -> Option<Value> {
    serde_json::from_slice(&std::fs::read(config()?).ok()?).ok()
}

/// Whether quickRS looks for songs in `dir`. None when quickRS isn't set up here.
pub fn knows(dir: &Path) -> Option<bool> {
    let listed = settings()?["library_dirs"].as_array()?.clone();
    Some(
        listed
            .iter()
            .filter_map(Value::as_str)
            .any(|d| Path::new(d) == dir),
    )
}

/// Add `dir` to the folders quickRS looks for songs in.
pub fn add(dir: &Path) -> Result<(), Error> {
    let path = config().ok_or_else(|| {
        Error::new(
            "quickRS isn't set up on this computer yet.",
            "Open it once, then try again.",
        )
    })?;
    let unreadable = |e: String| {
        Error::new(
            format!("quickRS's settings didn't open ({e})."),
            "Open quickRS once, then try again.",
        )
    };
    let bytes = std::fs::read(&path).map_err(|e| unreadable(e.to_string()))?;
    let mut config: Value =
        serde_json::from_slice(&bytes).map_err(|e| unreadable(e.to_string()))?;
    let mut listed = config["library_dirs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    listed.push(json!(dir.to_string_lossy()));
    config["library_dirs"] = Value::Array(listed);
    let text = serde_json::to_vec_pretty(&config).map_err(|e| unreadable(e.to_string()))?;
    fastframe_file::write(&path, text).map_err(|e| {
        Error::new(
            format!("Couldn't change quickRS's settings ({e})."),
            "Add the folder in quickRS instead.",
        )
    })
}

/// The name of the theme quickRS is set to, when quickRS has run here.
pub fn theme() -> Option<String> {
    settings()?["theme"].as_str().map(str::to_string)
}

/// Start quickRS.
pub fn launch() -> Result<(), Error> {
    let started = if cfg!(target_os = "macos") {
        Command::new("open").args(["-a", "quickRS"]).spawn()
    } else {
        Command::new("quickrs").spawn()
    };
    started.map(drop).map_err(|e| {
        Error::new(
            format!("quickRS didn't start ({e})."),
            "Open it yourself; the song is in its list.",
        )
    })
}
