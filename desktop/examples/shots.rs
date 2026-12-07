//! Draws the window's states off screen and saves each as a PNG: `cargo run -p tabpak-desktop --example shots -- <out folder>
//! [songs folder]`. Reads real songs from Songsterr, so it needs the network.

use std::path::{Path, PathBuf};

use eframe::egui;
use tabpak::convert::{Done, Step};
use tabpak::domain::Kind;
use tabpak::error::Error;
use tabpak::http::Http;
use tabpak::{cover, feedpak, song, songsterr};
use tabpak_desktop::ui::{App, Prefs, Progress, SIZE, Scene, Shown, SoundChoice};

fn main() {
    let mut args = std::env::args().skip(1);
    let out = PathBuf::from(args.next().expect("an output folder"));
    let songs = args.next().unwrap_or_default();
    std::fs::create_dir_all(&out).expect("the output folder");
    let saved = if songs.is_empty() {
        Vec::new()
    } else {
        feedpak::list_saved(Path::new(&songs))
    };
    let load = |id: u64| {
        let song = song::load_song(id, &Http).expect("the song loads");
        let cover = cover::fetch(song.videos().iter().map(|v| &v.id), &Http);
        (song, cover)
    };
    let (popek_song, popek_cover) = load(403656);
    let popek = |sound: SoundChoice, job: Option<Progress>| {
        Scene {
        query: "https://www.songsterr.com/a/wsa/popek-bollywodzka-produkcja-pakistanskie-disco-bass-tab-s403656"
            .into(),
        sound,
        saved: saved.clone(),
        stage: Shown::Song {
            song: Box::new(popek_song.clone()),
            cover: popek_cover.clone(),
            kind: Some(Kind::Bass),
            job,
        },
    }
    };
    let (many, many_cover) = load(455118);
    let done = Done {
        path: PathBuf::from(
            "Popek - Bollywodzka Produkcja Pakistanskie Disco (Songsterr sound).feedpak",
        ),
        parts: vec![("Electric Bass".into(), 959)],
        seconds: 240.1,
        audio: "Songsterr sound".into(),
        points: 0,
        measures: 129,
        in_step: Some((3, 3)),
        out_of_step: Vec::new(),
        notes: Vec::new(),
    };
    let states = [
        ("1-empty", Scene::default()),
        (
            "2-search",
            Scene {
                query: "master of puppets".into(),
                saved: saved.clone(),
                stage: Shown::Hits(
                    songsterr::search("master of puppets", &Http).expect("the search answers"),
                ),
                ..Scene::default()
            },
        ),
        ("3-song", popek(SoundChoice::Recording, None)),
        (
            "4-converting",
            popek(
                SoundChoice::Songsterr,
                Some(Progress::Running(Step::Audio, 0.62)),
            ),
        ),
        (
            "5-done",
            popek(SoundChoice::Songsterr, Some(Progress::Done(done))),
        ),
        (
            "6-many-parts",
            Scene {
                query: "https://www.songsterr.com/a/wsa/metallica-master-of-puppets-tab-s455118"
                    .into(),
                saved: saved.clone(),
                stage: Shown::Song {
                    song: Box::new(many),
                    cover: many_cover,
                    kind: None,
                    job: None,
                },
                ..Scene::default()
            },
        ),
        ("7-my-file", popek(SoundChoice::File, None)),
        (
            "8-failed",
            Scene {
                query: "https://www.songsterr.com/a/wsa/nothing-here-tab-s999999999".into(),
                saved: saved.clone(),
                stage: Shown::Failed(Error::new(
                    "Songsterr has no tab at this link.",
                    "Check the link and try again.",
                )),
                ..Scene::default()
            },
        ),
    ];
    // one window for all states: quickRS's look keeps its textures for the process
    let mut harness = egui_kittest::Harness::builder()
        .with_size(egui::vec2(SIZE[0], SIZE[1]))
        .with_pixels_per_point(2.0)
        .with_max_steps(64)
        .wgpu()
        .build_eframe(|cc| App::new(&cc.egui_ctx, Prefs::default()));
    for (name, scene) in states {
        harness.state_mut().set_scene(scene);
        // the keys that glide come to rest before the picture
        harness.run();
        let image = harness.render().expect("the frame renders");
        image
            .save(out.join(format!("{name}.png")))
            .expect("the picture saves");
        println!("{name}.png");
    }
}
