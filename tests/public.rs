//! This repo is public: no tracked file holds a path in someone's home folder, which tells who works here.

use std::path::Path;
use std::process::Command;

/// Home folders that belong to no one in particular.
const NO_ONE: [&str; 5] = ["user", "you", "runner", "Shared", "linuxbrew"];

/// The owners of the home folders `text` holds a path in.
fn owners(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    for root in ["/home/", "/Users/", "\\Users\\"] {
        for (at, _) in text.match_indices(root) {
            // inside a longer path or a web address, `home` is a folder like any other
            if text[..at].ends_with(|c: char| c.is_alphanumeric() || "._-~}".contains(c)) {
                continue;
            }
            let rest = text[at + root.len()..].trim_start_matches('\\');
            let end = rest
                .find(|c: char| !c.is_alphanumeric() && !"._-".contains(c))
                .unwrap_or(rest.len());
            let name = rest[..end].trim_matches('.');
            if !name.is_empty() && !NO_ONE.contains(&name) {
                found.push(name);
            }
        }
    }
    found
}

#[test]
fn a_home_folder_is_told_from_paths_like_it() {
    // cut in two, so that this file passes its own check
    for path in [
        concat!("songs = \"/home/", "ada/songs\""),
        concat!("file:///Users/", "ada.l/song.ogg"),
        concat!("\"C:\\\\Users\\\\", "ada\\\\song.ogg\""),
        concat!("C:\\Users\\", "ada\\song.ogg"),
    ] {
        assert_eq!(owners(path).len(), 1, "{path}");
    }
    for path in [
        "~/quickRS-songs",
        "/home/linuxbrew/.linuxbrew/bin",
        "https://example.com/home/tabs",
        "{root}/home/tabs",
        "/home/<you>/songs and /Users/$USER/songs",
        "every folder in /home/ has one owner",
    ] {
        assert_eq!(owners(path), Vec::<&str>::new(), "{path}");
    }
}

#[test]
fn no_tracked_file_names_a_home_folder() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let listed = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .expect("git runs");
    assert!(listed.status.success(), "this test needs a git checkout");
    let listed = String::from_utf8(listed.stdout).expect("file names are UTF-8");
    let files: Vec<&str> = listed
        .split_terminator('\0')
        .filter(|name| root.join(name).is_file())
        .collect();
    assert!(files.contains(&"Cargo.toml"), "git lists this checkout");
    let found: Vec<&str> = files
        .into_iter()
        .filter(|name| {
            let bytes = std::fs::read(root.join(name)).expect("a tracked file reads");
            !owners(&String::from_utf8_lossy(&bytes)).is_empty()
        })
        .collect();
    assert!(found.is_empty(), "a home folder's path is in {found:?}");
}
