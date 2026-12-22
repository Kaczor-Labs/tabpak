//! This repo is public: no tracked file holds a path in someone's home folder, which tells who works here.

#[test]
fn no_tracked_file_names_a_home_folder() {
    let path = r"(^|[^[:alnum:]_.~}-])(/home/|/Users/|\\Users\\|\\\\Users\\\\)[[:alnum:]]";
    let no_one = r"(/home|/Users)/(user|you|runner|Shared|linuxbrew)([^[:alnum:]]|$)";
    let found = std::process::Command::new("git")
        .args(["grep", "-nIE", "-e", path, "--and", "--not", "-e", no_one])
        .args(["--", "."])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("git runs");
    // 1 is git's "no line found"; 0 is a find, and anything else a search that broke
    assert_eq!(
        found.status.code(),
        Some(1),
        "a home folder's path, or git failed:\n{}{}",
        String::from_utf8_lossy(&found.stdout),
        String::from_utf8_lossy(&found.stderr)
    );
}
