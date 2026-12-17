//! The sidebar: the name plate, the songs made so far, the songs folder and quickRS.

use std::path::Path;

use eframe::egui::{self, Align2, Color32, Rect, Sense, pos2, vec2};
use qrs_ui::icons::{self, Icon};
use qrs_ui::paint::{self, Fill};
use qrs_ui::text::{self, Style};
use qrs_ui::theme::t;
use qrs_ui::widgets::{self, ButtonStyle};

use crate::{open::open_path, quickrs};
use tabpak::error::Error;

use super::drawing::{home_short, line, logo, para, side_caption, texture};
use super::{App, Stage};

/// Open the songs folder, made first when it isn't there yet.
fn open_folder(dir: &Path) -> Result<(), Error> {
    std::fs::create_dir_all(dir).map_err(|e| {
        Error::new(
            format!("Tabpak couldn't make the songs folder ({e})."),
            "Pick another folder with Change.",
        )
    })?;
    open_path(dir, false)
}

impl App {
    pub(super) fn sidebar(&mut self, ui: &mut egui::Ui, p: &egui::Painter, side: Rect) {
        let th = t();
        let ctx = ui.ctx().clone();
        paint::card(p, side, 30.0, false);
        let (x, w) = (side.min.x + 22.0, side.width() - 44.0);
        // the name plate
        let mark = Rect::from_min_size(pos2(x, side.min.y + 20.0), vec2(44.0, 44.0));
        if self.logo.is_none() {
            self.logo = logo(&ctx);
        }
        if let Some(logo) = &self.logo {
            p.image(
                logo.id(),
                mark,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        line(
            p,
            "Tabpak",
            pos2(mark.max.x + 14.0, mark.min.y + 3.0),
            17.0,
            800,
            th.text,
            w - 58.0,
        );
        line(
            p,
            "Songsterr to quickRS",
            pos2(mark.max.x + 14.0, mark.min.y + 25.0),
            11.0,
            500,
            th.caption,
            w - 58.0,
        );

        // the foot: the folder and quickRS
        let open = Rect::from_min_size(pos2(x, side.max.y - 22.0 - 40.0), vec2(w, 40.0));
        let open_key = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::O));
        if widgets::button(
            ui,
            open,
            "side-quickrs",
            "Open quickRS",
            "Ctrl O",
            ButtonStyle::default().icon(Icon::Play),
        )
        .clicked()
            || open_key
        {
            self.problem = quickrs::launch().err();
        }
        let half = (w - 8.0) / 2.0;
        let small = ButtonStyle {
            size: 12.0,
            r: Some(10.0),
            ..Default::default()
        };
        let folder = Rect::from_min_size(pos2(x, open.min.y - 12.0 - 30.0), vec2(half, 30.0));
        if widgets::button(ui, folder, "side-folder", "Open folder", "", small).clicked() {
            self.problem = open_folder(&self.prefs.songs_dir).err();
        }
        let change = folder.translate(vec2(half + 8.0, 0.0));
        if widgets::button(ui, change, "side-change", "Change\u{2026}", "", small).clicked()
            && let Some(dir) = rfd::FileDialog::new()
                .set_title("Where your songs go")
                .set_directory(&self.prefs.songs_dir)
                .pick_folder()
        {
            self.prefs.songs_dir = dir;
            self.problem = self.prefs.save().err();
            self.quickrs_knows = quickrs::knows(&self.prefs.songs_dir);
            self.refresh_saved(&ctx);
        }
        let mut fy = folder.min.y - 10.0;
        if self.quickrs_knows == Some(false) {
            let add = Rect::from_min_size(pos2(x, fy - 30.0), vec2(w, 30.0));
            if widgets::button(ui, add, "side-add", "Add this folder to quickRS", "", small)
                .clicked()
            {
                match quickrs::add(&self.prefs.songs_dir) {
                    Ok(()) => self.quickrs_knows = Some(true),
                    Err(error) => self.problem = Some(error),
                }
            }
            line(
                p,
                "quickRS doesn't look in this folder yet",
                pos2(x, add.min.y - 20.0),
                11.0,
                500,
                th.late,
                w,
            );
            fy = add.min.y - 28.0;
        }
        if let Some(problem) = &self.problem {
            // what went wrong with a file, a folder or quickRS, over the folder's name
            let about = problem.to_string();
            let st = Style::new(11.0, 500, th.miss);
            let rows = text::wrap(p.ctx(), &about, st, w).len() as f32;
            fy -= rows * (text::line_height(p.ctx(), st) + 3.0) + 8.0;
            para(p, &about, pos2(x, fy), 11.0, th.miss, w);
        }
        line(
            p,
            &home_short(&self.prefs.songs_dir),
            pos2(x, fy - 16.0),
            12.0,
            700,
            th.text_2,
            w,
        );
        side_caption(p, "Songs folder", pos2(x, fy - 34.0));
        let list_bottom = fy - 36.0 - 18.0;

        // the songs made so far
        let top = mark.max.y + 30.0;
        side_caption(p, "Your songs", pos2(x, top + 2.0));
        text::draw(
            p,
            &self.saved.len().to_string(),
            pos2(x + w, top),
            Align2::RIGHT_TOP,
            Style::new(12.0, 700, th.caption),
            None,
        );
        let row_h = 52.0;
        let rows = ((list_bottom - top - 26.0) / row_h).floor().max(0.0) as usize;
        if self.saved.is_empty() {
            para(
                p,
                "Songs you convert show here, newest first.",
                pos2(x, top + 28.0),
                12.0,
                th.caption,
                w,
            );
        }
        let mut again = None;
        let on_stage = if let Stage::Song(loaded) = &self.stage {
            loaded.song.songsterr_id()
        } else {
            None
        };
        for (i, s) in self.saved.iter().take(rows).enumerate() {
            let row = Rect::from_min_size(
                pos2(side.min.x + 10.0, top + 24.0 + i as f32 * row_h),
                vec2(side.width() - 20.0, row_h),
            );
            let resp = widgets::interact(ui, row, ("saved", i), Sense::click());
            let current = s.song_id().is_some() && s.song_id() == on_stage;
            if current {
                paint::inset(p, row.shrink2(vec2(0.0, 2.0)), Some(14.0), 2.0, Fill::Base);
            }
            if resp.hovered() {
                if !current {
                    paint::rrect(p, row.shrink2(vec2(0.0, 2.0)), 14.0, th.base_hi);
                }
                if s.song_id().is_some() {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
            }
            let art = Rect::from_min_size(pos2(x, row.center().y - 20.0), vec2(40.0, 40.0));
            if !self.covers.contains_key(&s.path)
                && let Some(tex) = s
                    .cover
                    .as_ref()
                    .and_then(|jpeg| texture(&ctx, &s.path.to_string_lossy(), jpeg))
            {
                self.covers.insert(s.path.clone(), tex);
            }
            let tex = self.covers.get(&s.path).map(|c| c.id());
            paint::art(p, tex, art, 9.0, tex.is_none());
            if tex.is_none() {
                icons::icon(p, Icon::Music, art.center(), 14.0, th.text_3);
            }
            let tw = row.max.x - art.max.x - 22.0;
            line(
                p,
                &s.title,
                pos2(art.max.x + 12.0, row.center().y - 17.0),
                13.0,
                700,
                if current { th.accent } else { th.text },
                tw,
            );
            let mut under = s.artist.clone();
            if s.songsterr_sound() {
                under.push_str("  \u{00b7}  Songsterr sound");
            } else if !s.parts.is_empty() {
                under.push_str(&format!(
                    "  \u{00b7}  {} part{}",
                    s.parts.len(),
                    if s.parts.len() == 1 { "" } else { "s" }
                ));
            }
            line(
                p,
                &under,
                pos2(art.max.x + 12.0, row.center().y + 2.0),
                11.0,
                500,
                th.caption,
                tw,
            );
            if resp.clicked() {
                again = s.song_id();
            }
        }
        if self.saved.len() > rows && rows > 0 {
            let more = format!("and {} more in the folder", self.saved.len() - rows);
            line(
                p,
                &more,
                pos2(x, top + 26.0 + rows as f32 * row_h),
                11.0,
                500,
                th.caption,
                w,
            );
        }
        if let Some(id) = again {
            self.query = id.to_string();
            self.ask(&ctx);
        }
    }
}
