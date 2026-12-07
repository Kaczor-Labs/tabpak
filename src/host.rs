//! The computer tabpak runs on: the home and songs folders, the helper programs it runs, opening files, and
//! how many threads stem work may take.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::Error;

/// Folders a Mac app started from Finder doesn't have on its PATH.
const EXTRA_DIRS: [&str; 4] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

pub fn home() -> PathBuf {
    home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// The folder songs go to unless the player picks another.
pub fn default_songs_dir() -> PathBuf {
    home().join("quickRS-songs")
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(home_dir().map(|home| home.join(".local/bin")));
    dirs.extend(EXTRA_DIRS.iter().map(PathBuf::from));
    dirs
}

pub fn find_tool(name: &str) -> Option<PathBuf> {
    search_dirs()
        .into_iter()
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// How to install a helper program tabpak runs.
pub fn install_hint(name: &str) -> String {
    format!("In Terminal: brew install {name}")
}

/// A helper program ready to run, with the folders it looks for its own helpers in.
pub(crate) fn tool(name: &str) -> Result<Command, Error> {
    let path = find_tool(name)
        .ok_or_else(|| Error::new(format!("{name} isn't installed."), install_hint(name)))?;
    let mut cmd = Command::new(path);
    if let Ok(joined) = std::env::join_paths(search_dirs()) {
        cmd.env("PATH", joined); // yt-dlp looks for its own helpers there
    }
    Ok(cmd)
}

/// How many threads Songsterr's stems may take: `TABPAK_STEM_WORKERS` when it is set, else one a core.
pub fn stem_workers() -> NonZeroUsize {
    std::env::var("TABPAK_STEM_WORKERS")
        .ok()
        .and_then(|value| value.parse().ok())
        .or_else(|| std::thread::available_parallelism().ok())
        .unwrap_or(NonZeroUsize::MIN)
}

/// Open a file or folder in the computer's file browser; `reveal` shows a file in its folder instead.
pub fn open_path(path: &Path, reveal: bool) -> Result<(), Error> {
    let mut cmd = if cfg!(windows) {
        Command::new("explorer")
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        if reveal {
            c.arg("-R");
        }
        c
    } else {
        Command::new("xdg-open")
    };
    let target = if reveal && !cfg!(target_os = "macos") {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    cmd.arg(target).spawn().map(drop).map_err(|e| {
        Error::new(
            format!("{} didn't open ({e}).", target.display()),
            "Open it from your file browser.",
        )
    })
}
