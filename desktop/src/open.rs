//! Opening files and folders in the computer's file browser.

use std::path::Path;
use std::process::Command;

use tabpak::error::Error;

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
