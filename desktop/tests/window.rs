//! The window draws its states without the network, built the way the app builds it.

use eframe::egui;
use egui_kittest::Harness;
use tabpak::error::Error;
use tabpak_desktop::ui::{App, Prefs, SIZE, Scene, Shown};

fn frame(harness: &mut Harness<'_, App>) -> image::RgbaImage {
    harness.run();
    harness.render().expect("the frame renders")
}

/// How many pixels differ between two frames.
fn changed(a: &image::RgbaImage, b: &image::RgbaImage) -> usize {
    a.pixels().zip(b.pixels()).filter(|(x, y)| x != y).count()
}

#[test]
fn every_offline_state_draws() {
    // one window for all states: quickRS's look keeps its textures for the process
    let mut harness = Harness::builder()
        .with_size(egui::vec2(SIZE[0], SIZE[1]))
        .with_max_steps(64)
        .wgpu()
        .build_eframe(|cc| App::new(&cc.egui_ctx, Prefs::default()));
    let empty = frame(&mut harness);
    let base = *empty.get_pixel(2, 2);
    let painted = empty.pixels().filter(|p| **p != base).count();
    assert!(
        painted > 100_000,
        "the sidebar and the stage are drawn, got {painted} px"
    );

    harness.state_mut().set_scene(Scene {
        stage: Shown::Failed(Error::new(
            "Songsterr has no tab at this link.",
            "Check the link and try again.",
        )),
        ..Scene::default()
    });
    let failed = frame(&mut harness);
    assert!(
        changed(&empty, &failed) > 5_000,
        "the failure replaces the three steps"
    );

    harness.state_mut().set_scene(Scene {
        stage: Shown::Hits(Vec::new()),
        ..Scene::default()
    });
    let none = frame(&mut harness);
    assert!(
        changed(&failed, &none) > 1_000,
        "no hits says so in its own words"
    );
}
