//! The terminal program builds and tests without the window: nothing the `tabpak` package depends on, also for
//! its tests and build scripts, draws, opens a file picker or reads the clipboard. Those crates belong to
//! `tabpak-desktop`.

use std::process::Command;

const WINDOW_ONLY: [&str; 12] = [
    "eframe",
    "egui",
    "wgpu",
    "glow",
    "glutin",
    "winit",
    "rfd",
    "arboard",
    "qrs-ui",
    "fastframe-graphics",
    "fastframe-dirs",
    "fastframe-file",
];

#[test]
fn the_terminal_program_needs_no_window_crate() {
    let tree = Command::new(env!("CARGO"))
        .args(["tree", "-p", "tabpak", "--offline", "--locked"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo runs");
    assert!(
        tree.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&tree.stderr)
    );
    let text = String::from_utf8_lossy(&tree.stdout);
    let mut found: Vec<&str> = text
        .split_whitespace()
        .filter(|word| {
            WINDOW_ONLY.iter().any(|name| {
                word.strip_prefix(name)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_']))
            })
        })
        .collect();
    found.sort_unstable();
    found.dedup();
    assert!(
        found.is_empty(),
        "tabpak depends on window crates: {}",
        found.join(", ")
    );
}
