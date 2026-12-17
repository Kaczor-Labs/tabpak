//! The stage under the field: the three steps, the search hits, and the song with its sound, parts and convert
//! row.

use eframe::egui::{self, Align2, Rect, Sense, pos2, vec2};
use qrs_ui::icons::{self, Icon};
use qrs_ui::paint::{self, Fill};
use qrs_ui::text::{self, Style};
use qrs_ui::theme::t;
use qrs_ui::widgets::{self, ButtonStyle, Segmented};

use crate::{open::open_path, quickrs};
use tabpak::convert::{Source, Step};
use tabpak::domain::{Kind, Offset, clock};
use tabpak::feedpak::Saved;
use tabpak::song::PlannedStem;

use super::drawing::{
    caption, density_strip, line, line_mid, notice, para, part_label, texture, thousands,
};
use super::{App, Job, Loaded, SoundChoice, Stage};

const OFFSET_ERROR: &str = "Type the shift in milliseconds, like -30 or 12.5.";

/// How far to shift the notes: what the box holds, when the sound is the player's own file.
pub(super) fn offset_seconds(source: &Source, offset_ms: &str) -> Result<Offset, &'static str> {
    if !matches!(source, Source::File(_)) || offset_ms.trim().is_empty() {
        return Ok(Offset::ZERO);
    }
    Offset::parse_ms(offset_ms).ok_or(OFFSET_ERROR)
}

impl Job {
    /// Forget a finished conversion once the player changes what it was made from; one under way goes on.
    pub(super) fn forget_result(&mut self) {
        if !matches!(self, Job::Running { .. }) {
            *self = Job::Idle;
        }
    }
}

impl Loaded {
    /// Whether Convert can start, or what to do first.
    pub(super) fn ready(&self, has_ytdlp: bool) -> Result<(), &'static str> {
        if !self.picked.contains(&true) {
            return Err("Switch on at least one part");
        }
        match self.sound {
            SoundChoice::Recording if self.song.videos().is_empty() => {
                Err("No recording is synced to this tab: pick another sound")
            }
            SoundChoice::Recording if !has_ytdlp => {
                Err("Recordings need yt-dlp: install it, or pick Songsterr sound")
            }
            SoundChoice::Songsterr if !self.song.has_songsterr_sound() => {
                Err("Songsterr has no sound for this tab: pick another sound")
            }
            SoundChoice::File => match &self.file {
                None => Err("Browse for your audio file first"),
                Some(file) => {
                    offset_seconds(&Source::File(file.clone()), &self.offset_ms).map(drop)
                }
            },
            _ => Ok(()),
        }
    }
}

impl App {
    pub(super) fn empty(&self, p: &egui::Painter, r: Rect) {
        let th = t();
        line(
            p,
            "Three steps to a new song in quickRS",
            r.min,
            20.0,
            800,
            th.text,
            r.width(),
        );
        let steps = [
            (
                "1",
                "Find the song",
                "Paste its link from songsterr.com, or type its name above and pick it from the list.",
            ),
            (
                "2",
                "Pick the sound and your parts",
                "The real recording from YouTube, or Songsterr's own playback with your instrument on a track you can mute.",
            ),
            (
                "3",
                "Press Convert",
                "The song lands in your songs folder as a feedpak. quickRS shows it the next time it looks.",
            ),
        ];
        let mut y = r.min.y + 48.0;
        for (n, title, about) in steps {
            let row = Rect::from_min_size(pos2(r.min.x, y), vec2(r.width(), 78.0));
            paint::inset(p, row, Some(16.0), 3.0, Fill::Base);
            text::draw(
                p,
                n,
                pos2(row.min.x + 30.0, row.center().y),
                Align2::CENTER_CENTER,
                Style::new(22.0, 800, th.accent),
                None,
            );
            line(
                p,
                title,
                pos2(row.min.x + 60.0, row.min.y + 16.0),
                15.0,
                800,
                th.text,
                row.width() - 80.0,
            );
            line(
                p,
                about,
                pos2(row.min.x + 60.0, row.min.y + 42.0),
                12.0,
                500,
                th.caption,
                row.width() - 80.0,
            );
            y += 92.0;
        }
        if !self.has_ytdlp {
            let needs = "Real recordings need yt-dlp (in Terminal: brew install yt-dlp). Songsterr's sound works without it.";
            line(
                p,
                needs,
                pos2(r.min.x, y + 6.0),
                12.0,
                500,
                th.caption,
                r.width(),
            );
        }
    }

    pub(super) fn hits(&mut self, ui: &mut egui::Ui, p: &egui::Painter, r: Rect) {
        let th = t();
        let have: Vec<u64> = self.saved.iter().filter_map(Saved::song_id).collect();
        let Stage::Hits(hits) = &self.stage else {
            return;
        };
        if hits.is_empty() {
            notice(
                p,
                r,
                Icon::Search,
                th.caption,
                "Nothing on Songsterr by that name",
                "Check the spelling, or paste the song's link instead.",
            );
            return;
        }
        let row_h = 40.0;
        let rows = (((r.height() - 28.0) / row_h) as usize).min(hits.len());
        let found = if rows < hits.len() {
            format!("The first {rows} of {} songs on Songsterr", hits.len())
        } else {
            format!(
                "{} song{} on Songsterr",
                hits.len(),
                if hits.len() == 1 { "" } else { "s" }
            )
        };
        caption(p, &found, r.min);
        let mut chosen = None;
        for (i, hit) in hits.iter().take(rows).enumerate() {
            let row = Rect::from_min_size(
                pos2(r.min.x - 10.0, r.min.y + 26.0 + i as f32 * row_h),
                vec2(r.width() + 20.0, row_h),
            );
            let resp = widgets::interact(ui, row, ("hit", i), Sense::click());
            if resp.hovered() {
                paint::rrect(p, row.shrink2(vec2(0.0, 2.0)), 12.0, th.base_hi);
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            } else if i > 0 {
                p.rect_filled(
                    Rect::from_min_size(pos2(r.min.x, row.min.y), vec2(r.width(), 1.0)),
                    0.0,
                    th.divider,
                );
            }
            line(
                p,
                &hit.title,
                pos2(r.min.x, row.min.y + 4.0),
                14.0,
                700,
                th.text,
                r.width() - 270.0,
            );
            line(
                p,
                &hit.artist,
                pos2(r.min.x, row.min.y + 22.0),
                11.0,
                500,
                th.caption,
                r.width() - 270.0,
            );
            let mut x = r.max.x;
            for (label, has) in [("Bass", hit.has_bass), ("Guitar", hit.has_guitar)] {
                let wd = text::width(ui.ctx(), label, Style::new(11.0, 700, th.text_2)) + 18.0;
                if has {
                    let chip =
                        Rect::from_min_size(pos2(x - wd, row.center().y - 11.0), vec2(wd, 22.0));
                    paint::inset(p, chip, Some(8.0), 2.0, Fill::Base);
                    text::draw(
                        p,
                        label,
                        chip.center(),
                        Align2::CENTER_CENTER,
                        Style::new(11.0, 700, th.text_2),
                        None,
                    );
                }
                x -= wd + 8.0;
            }
            if have.contains(&hit.song_id) {
                let st = Style::new(11.0, 700, th.hit);
                let wd = text::width(ui.ctx(), "In your songs", st);
                text::draw(
                    p,
                    "In your songs",
                    pos2(x - 6.0, row.center().y),
                    Align2::RIGHT_CENTER,
                    st,
                    None,
                );
                icons::icon(
                    p,
                    Icon::Check,
                    pos2(x - wd - 18.0, row.center().y),
                    12.0,
                    th.hit,
                );
            }
            if resp.clicked() {
                chosen = Some(hit.song_id);
            }
        }
        if let Some(id) = chosen {
            self.load(ui.ctx(), id);
        }
    }

    pub(super) fn song(&mut self, ui: &mut egui::Ui, p: &egui::Painter, r: Rect) {
        let th = t();
        let ctx = ui.ctx().clone();
        let Stage::Song(loaded) = &mut self.stage else {
            return;
        };
        let running = matches!(loaded.job, Job::Running { .. });

        // the song
        let art = Rect::from_min_size(r.min, vec2(132.0, 132.0));
        if let (Some(jpeg), Some(id)) = (loaded.cover_jpeg.take(), loaded.song.songsterr_id()) {
            loaded.cover = texture(&ctx, &format!("song-{id}"), &jpeg);
        }
        let song = &loaded.song;
        paint::art(p, loaded.cover.as_ref().map(|c| c.id()), art, 20.0, true);
        if loaded.cover.is_none() {
            icons::icon(p, Icon::Music, art.center(), 40.0, th.caption);
        }
        let (tx, tw) = (art.max.x + 24.0, r.max.x - art.max.x - 24.0);
        caption(p, "Songsterr tab", pos2(tx, r.min.y + 6.0));
        // a long title steps down in size before it is cut
        let size = [34.0, 28.0, 23.0]
            .into_iter()
            .find(|s| text::width(&ctx, &song.title, Style::new(*s, 800, th.text)) <= tw)
            .unwrap_or(23.0);
        line(
            p,
            &song.title,
            pos2(tx, r.min.y + 26.0 + (34.0 - size) * 0.6),
            size,
            800,
            th.text,
            tw,
        );
        let (seconds, real) = loaded.length;
        let about = format!(
            "{}  \u{00b7}  {}{}  \u{00b7}  {} measures  \u{00b7}  tabbed by {}",
            song.artist,
            clock(seconds),
            if real { "" } else { " at the tab's tempo" },
            song.measures,
            song.transcriber
        );
        line(
            p,
            &about,
            pos2(tx, r.min.y + 76.0),
            14.0,
            500,
            th.text_2,
            tw,
        );
        let synced = loaded.synced;
        let sync = match synced {
            None => "No recording is synced to this tab: use Songsterr's sound".to_string(),
            Some(points) if points >= song.measures => {
                "Synced to the recording  \u{00b7}  every measure".to_string()
            }
            Some(points) => format!(
                "Synced to the recording  \u{00b7}  {points} of {} measures",
                song.measures
            ),
        };
        let chip_w = text::width(&ctx, &sync, Style::new(12.0, 700, th.text_2)) + 44.0;
        let chip = Rect::from_min_size(pos2(tx, r.min.y + 102.0), vec2(chip_w.min(tw), 28.0));
        paint::inset(p, chip, Some(10.0), 2.0, Fill::Base);
        paint::dot(
            p,
            pos2(chip.min.x + 16.0, chip.center().y),
            4.0,
            if synced.is_none() { th.late } else { th.hit },
        );
        text::draw(
            p,
            &sync,
            pos2(chip.min.x + 30.0, chip.center().y),
            Align2::LEFT_CENTER,
            Style::new(12.0, 700, th.text_2),
            Some(chip.width() - 40.0),
        );

        // the convert row sits at the bottom; the sound and the parts share what's between
        let foot = Rect::from_min_max(pos2(r.min.x, r.max.y - 50.0), r.max);
        let body = Rect::from_min_max(
            pos2(r.min.x, art.max.y + 26.0),
            pos2(r.max.x, foot.min.y - 22.0),
        );
        let parts_w = (body.width() * 0.55).round();
        let left = Rect::from_min_max(body.min, pos2(body.max.x - parts_w - 28.0, body.max.y));
        let right = Rect::from_min_max(pos2(body.max.x - parts_w, body.min.y), body.max);

        // 1: the sound
        caption(p, "1  The sound", left.min);
        let seg = Rect::from_min_size(
            pos2(left.min.x, left.min.y + 24.0),
            vec2(left.width(), 46.0),
        );
        let mut options = Segmented::new(&SoundChoice::LABELS, Some(loaded.sound.index()));
        options.size = 13.0;
        let natural = widgets::segment_widths(&ctx, &SoundChoice::LABELS, 13.0, options.pad);
        // every label whole when there is room, the spare shared out; never wider than the track
        let room = seg.width() - 2.0 * options.pad - 2.0 * options.gap;
        let wanted: f32 = natural.iter().sum();
        options.widths = Some(if wanted <= room {
            natural.iter().map(|w| w + (room - wanted) / 3.0).collect()
        } else {
            natural
                .iter()
                .map(|w| (w * room / wanted).floor())
                .collect()
        });
        let (_, clicked) = widgets::segmented(ui, seg, "sound", &options);
        if let Some(choice) = clicked.filter(|_| !running) {
            loaded.sound = SoundChoice::from_index(choice);
            self.prefs.sound = loaded.sound;
            loaded.job.forget_result();
        }
        let about = match loaded.sound {
            SoundChoice::Recording if self.has_ytdlp => {
                "The real recording, from the YouTube video Songsterr synced to the tab measure by measure."
            }
            SoundChoice::Recording => {
                "The real recording, from YouTube. It needs yt-dlp: in Terminal, brew install yt-dlp."
            }
            SoundChoice::Songsterr => {
                "Songsterr's own playback. Each part you pick gets its own track, so in quickRS you can mute it and play it yourself."
            }
            SoundChoice::File => {
                "Your own audio file, with the notes placed by Songsterr's sync for the song's video."
            }
        };
        let mut y = para(
            p,
            about,
            pos2(left.min.x, seg.max.y + 12.0),
            12.0,
            th.caption,
            left.width(),
        ) + 10.0;
        if loaded.sound == SoundChoice::File {
            let well = Rect::from_min_size(pos2(left.min.x, y), vec2(left.width() - 110.0, 40.0));
            paint::inset(p, well, Some(12.0), 3.0, Fill::Base);
            let name = loaded
                .file
                .as_ref()
                .and_then(|f| f.file_name())
                .map(|n| n.to_string_lossy().into_owned());
            let (label, color) = match &name {
                Some(n) => (n.as_str(), th.text),
                None => ("No file picked", th.caption),
            };
            line(
                p,
                label,
                pos2(well.min.x + 14.0, well.min.y + 11.0),
                14.0,
                500,
                color,
                well.width() - 28.0,
            );
            let browse = Rect::from_min_size(pos2(well.max.x + 10.0, y + 2.0), vec2(100.0, 36.0));
            if widgets::button(
                ui,
                browse,
                "browse",
                "Browse\u{2026}",
                "",
                ButtonStyle {
                    enabled: !running,
                    ..ButtonStyle::default()
                },
            )
            .clicked()
                && !running
                && let Some(f) = rfd::FileDialog::new()
                    .set_title("Your audio file")
                    .add_filter("Audio", &["mp3", "m4a", "flac", "wav", "ogg", "opus"])
                    .pick_file()
            {
                loaded.file = Some(f);
                loaded.job.forget_result();
            }
            y += 52.0;
            line(
                p,
                "Shift the notes (ms)",
                pos2(left.min.x, y + 2.0),
                12.0,
                700,
                th.text_2,
                left.width() - 110.0,
            );
            line(
                p,
                "Plus plays them later, minus earlier",
                pos2(left.min.x, y + 19.0),
                11.0,
                500,
                th.caption,
                left.width() - 110.0,
            );
            let off = Rect::from_min_size(pos2(left.max.x - 100.0, y), vec2(100.0, 34.0));
            paint::inset(p, off, Some(10.0), 3.0, Fill::Base);
            let edit = egui::TextEdit::singleline(&mut loaded.offset_ms)
                .id(egui::Id::new("offset"))
                .frame(egui::Frame::NONE)
                .font(egui::FontId::new(14.0, text::family(500)))
                .text_color(th.text)
                .hint_text(egui::RichText::new("0").color(th.caption))
                .desired_width(off.width() - 24.0)
                .interactive(!running);
            let typed = ui.put(
                Rect::from_min_size(
                    pos2(off.min.x + 12.0, off.min.y + 8.0),
                    vec2(off.width() - 24.0, 20.0),
                ),
                edit,
            );
            if typed.changed() {
                loaded.job.forget_result();
            }
        }

        // 2: the parts
        let Stage::Song(loaded) = &mut self.stage else {
            return;
        };
        let song = &loaded.song;
        let count = loaded.picked.iter().filter(|on| **on).count();

        // what quickRS will get: the tracks its mixer shows
        let mut tracks: Vec<(String, &str)> = Vec::new();
        match loaded.sound {
            SoundChoice::Songsterr => {
                let picked: Vec<usize> = song
                    .parts
                    .iter()
                    .zip(&loaded.picked)
                    .filter(|(_, on)| **on)
                    .map(|(part, _)| part.index)
                    .collect();
                for stem in song.stem_plan(&picked) {
                    tracks.push(match stem {
                        PlannedStem::Part(part) => (part_label(&part.name), "its own track"),
                        PlannedStem::Backing => (PlannedStem::BACKING_NAME.into(), "one track"),
                        PlannedStem::Full => {
                            (PlannedStem::FULL_NAME.into(), "for players without a mixer")
                        }
                    });
                }
            }
            SoundChoice::Recording => tracks.push((
                "The recording".into(),
                if song.videos().is_empty() {
                    "no video to take it from"
                } else {
                    "one track, from YouTube"
                },
            )),
            SoundChoice::File => tracks.push(("Your file".into(), "one track")),
        }
        let room = left.max.y
            - (y + if loaded.sound == SoundChoice::File {
                46.0
            } else {
                0.0
            })
            - 8.0;
        if loaded.sound != SoundChoice::File && room >= 70.0 {
            let rows = (((room - 44.0) / 26.0) as usize).min(tracks.len());
            let well = Rect::from_min_size(
                pos2(left.min.x, y + 4.0),
                vec2(left.width(), 40.0 + rows as f32 * 26.0),
            );
            paint::inset(p, well, Some(16.0), 3.0, Fill::Base);
            caption(
                p,
                "What quickRS's mixer gets",
                pos2(well.min.x + 18.0, well.min.y + 14.0),
            );
            for (i, (name, about)) in tracks.iter().take(rows).enumerate() {
                let ry = well.min.y + 38.0 + i as f32 * 26.0;
                let (name, about) = if i + 1 == rows && tracks.len() > rows {
                    (format!("and {} more", tracks.len() - rows + 1), "")
                } else {
                    (name.clone(), *about)
                };
                paint::dot(p, pos2(well.min.x + 24.0, ry + 9.0), 3.0, th.accent);
                let drawn = line_mid(
                    p,
                    &name,
                    pos2(well.min.x + 38.0, ry),
                    13.0,
                    700,
                    th.text,
                    well.width() * 0.55,
                );
                line(
                    p,
                    about,
                    pos2(drawn.max.x + 12.0, ry + 1.0),
                    12.0,
                    500,
                    th.caption,
                    well.max.x - drawn.max.x - 28.0,
                );
            }
        }
        caption(p, "2  Your parts", right.min);
        let total = format!(
            "bars: where it plays, taller is busier  \u{00b7}  {count} of {} picked",
            song.parts.len()
        );
        text::draw(
            p,
            &total,
            pos2(right.max.x, right.min.y),
            Align2::RIGHT_TOP,
            Style::new(12.0, 500, th.caption),
            None,
        );
        let panel = Rect::from_min_max(pos2(right.min.x, right.min.y + 24.0), right.max);
        paint::display(p, panel, Some(18.0), 4.0);
        let view = panel.shrink2(vec2(0.0, 8.0));
        let row_h = (view.height() / song.parts.len() as f32).clamp(36.0, 50.0);
        let over = (row_h * song.parts.len() as f32 - view.height()).max(0.0);
        if over > 0.0 && ui.rect_contains_pointer(panel) {
            loaded.parts_scroll -= ctx.input(|i| i.smooth_scroll_delta.y);
        }
        loaded.parts_scroll = loaded.parts_scroll.clamp(0.0, over);
        if over > 0.0 {
            let rail = Rect::from_min_max(
                pos2(panel.max.x - 7.0, view.min.y + 4.0),
                pos2(panel.max.x - 4.0, view.max.y - 4.0),
            );
            let len = rail.height() * view.height() / (view.height() + over);
            let top = rail.min.y + (rail.height() - len) * loaded.parts_scroll / over;
            paint::pill(
                p,
                Rect::from_min_size(pos2(rail.min.x, top), vec2(rail.width(), len)),
                th.divider,
            );
        }
        let full = p;
        let p = &full.with_clip_rect(view);
        let switch = widgets::switch_size("sm");
        for (i, part) in song.parts.iter().enumerate() {
            let row = Rect::from_min_size(
                pos2(
                    panel.min.x + 8.0,
                    view.min.y + i as f32 * row_h - loaded.parts_scroll,
                ),
                vec2(panel.width() - 16.0, row_h),
            );
            if !row.intersects(view) {
                continue;
            }
            let on = loaded.picked[i];
            let resp = widgets::interact(ui, row.intersect(view), ("part", i), Sense::click());
            if resp.hovered() && !running {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if i > 0 {
                p.rect_filled(
                    Rect::from_min_size(
                        pos2(row.min.x + 8.0, row.min.y),
                        vec2(row.width() - 16.0, 1.0),
                    ),
                    0.0,
                    th.divider,
                );
            }
            let sw = Rect::from_min_size(
                pos2(row.min.x + 10.0, row.center().y - switch.y / 2.0),
                switch,
            );
            widgets::draw_switch(p, sw, egui::Id::new(("part-switch", i)), on);
            let strip_w = (row.width() * 0.28).round();
            let name_x = sw.max.x + 14.0;
            let name_w = row.max.x - strip_w - 24.0 - name_x;
            let facts = format!(
                "{}  \u{00b7}  {}  \u{00b7}  {} notes",
                if part.kind == Kind::Bass {
                    "Bass"
                } else {
                    "Guitar"
                },
                part.tuning_name,
                thousands(part.notes)
            );
            let ink = if on { th.text } else { th.text_2 };
            line_mid(
                p,
                &part_label(&part.name),
                pos2(name_x, row.center().y - 17.0),
                14.0,
                700,
                ink,
                name_w,
            );
            line(
                p,
                &facts,
                pos2(name_x, row.center().y + 2.0),
                11.0,
                500,
                th.caption,
                name_w,
            );
            let strip = Rect::from_min_size(
                pos2(row.max.x - strip_w - 10.0, row.center().y - 9.0),
                vec2(strip_w, 18.0),
            );
            density_strip(p, strip, &part.density, on);
            if resp.clicked() && !running {
                loaded.picked[i] = !on;
                loaded.job.forget_result();
            }
        }
        let p = full;

        // 3: convert, and how it's going
        let ready = loaded.ready(self.has_ytdlp);
        let go = Rect::from_min_size(foot.min, vec2(200.0, 46.0));
        let done = matches!(loaded.job, Job::Done(_));
        // once the song is made, quickRS is the next step: the glass key moves there
        let st = ButtonStyle {
            enabled: ready.is_ok() && !running,
            ..if done {
                ButtonStyle::default().size(15.0)
            } else {
                ButtonStyle::primary().size(15.0)
            }
        };
        let label = if running {
            "Converting\u{2026}"
        } else if done {
            "Convert again"
        } else {
            "Convert"
        };
        let pressed = widgets::button(ui, go, "go", label, "Ctrl Enter", st).clicked()
            || ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
        let (status, fraction, bad): (String, f32, bool) = match &loaded.job {
            Job::Idle => (
                ready
                    .map(|()| "Ready".to_string())
                    .unwrap_or_else(str::to_string),
                0.0,
                false,
            ),
            Job::Running {
                step: Step::Audio,
                fraction: f,
                ..
            } => (
                format!("Getting the sound  \u{00b7}  {:.0}%", f.max(0.0) * 100.0),
                0.05 + 0.6 * f.max(0.0),
                false,
            ),
            Job::Running {
                step: Step::Sync, ..
            } => ("Placing the notes on the sound".into(), 0.68, false),
            Job::Running {
                step: Step::Pack,
                fraction: f,
                ..
            } => ("Writing the song".into(), 0.7 + 0.3 * f.max(0.0), false),
            Job::Done(_) => ("In your songs folder".into(), 1.0, false),
            Job::Failed(error) => (error.to_string(), 0.0, true),
        };
        let done_path = if let Job::Done(done) = &loaded.job {
            Some(done.path.clone())
        } else {
            None
        };
        let keys_w = if done_path.is_some() { 300.0 } else { 0.0 };
        let sx = go.max.x + 22.0;
        let sw = foot.max.x - sx - keys_w;
        if bad {
            para(p, &status, pos2(sx, foot.min.y), 13.0, th.miss, sw);
        } else if let Job::Done(done) = &loaded.job {
            let notes: usize = done.parts.iter().map(|(_, n)| n).sum();
            let mut facts = format!(
                "{} part{}  \u{00b7}  {} notes",
                done.parts.len(),
                if done.parts.len() == 1 { "" } else { "s" },
                thousands(notes)
            );
            if done.in_step.is_some_and(|(_, places)| places > 0) && done.out_of_step.is_empty() {
                facts.push_str("  \u{00b7}  in sync");
            }
            paint::dot(p, pos2(sx + 5.0, foot.min.y + 14.0), 5.0, th.hit);
            line(
                p,
                &status,
                pos2(sx + 20.0, foot.min.y + 4.0),
                14.0,
                700,
                th.text,
                sw - 20.0,
            );
            line(
                p,
                &facts,
                pos2(sx + 20.0, foot.min.y + 27.0),
                12.0,
                500,
                th.caption,
                sw - 20.0,
            );
        } else {
            line(
                p,
                &status,
                pos2(sx, foot.min.y + 4.0),
                14.0,
                700,
                th.text,
                sw,
            );
            let bar = Rect::from_min_size(pos2(sx, foot.min.y + 30.0), vec2(sw, 10.0));
            paint::inset(p, bar, Some(5.0), 2.0, Fill::Base);
            if fraction > 0.0 {
                paint::pill(
                    p,
                    Rect::from_min_size(
                        bar.min,
                        vec2((bar.width() * fraction).max(10.0), bar.height()),
                    ),
                    th.accent,
                );
            }
        }
        if let Some(path) = done_path {
            let show = Rect::from_min_size(
                pos2(foot.max.x - 284.0, foot.min.y + 5.0),
                vec2(136.0, 36.0),
            );
            if widgets::button(
                ui,
                show,
                "reveal",
                "Show the file",
                "",
                ButtonStyle::default(),
            )
            .clicked()
            {
                self.problem = open_path(&path, true).err();
            }
            let open = Rect::from_min_size(
                pos2(foot.max.x - 136.0, foot.min.y + 5.0),
                vec2(136.0, 36.0),
            );
            if widgets::button(
                ui,
                open,
                "quickrs",
                "Play in quickRS",
                "",
                ButtonStyle::main(),
            )
            .clicked()
            {
                self.problem = quickrs::launch().err();
            }
        }
        if let Job::Done(done) = &loaded.job
            && let Some(first) = done.warnings().next()
        {
            // the first warning on the line, all of them on hover
            let more = done.warnings().count() - 1;
            let shown = if more == 0 {
                first.clone()
            } else {
                format!("{first}  \u{00b7}  and {more} more")
            };
            let drawn = line(
                p,
                &shown,
                pos2(r.min.x, foot.max.y + 4.0),
                11.0,
                500,
                if !done.out_of_step.is_empty() {
                    th.miss
                } else {
                    th.caption
                },
                r.width(),
            );
            if more > 0 {
                let all: Vec<&str> = done.warnings().map(String::as_str).collect();
                widgets::interact(ui, drawn, "warnings", Sense::hover())
                    .on_hover_text(all.join("\n"));
            }
        }
        if pressed && ready.is_ok() && !running {
            self.start(&ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn desktop_offset_rejects_invalid_file_text() {
        let source = Source::File(PathBuf::from("audio.wav"));
        let invalid = [
            "abc",
            "NaN",
            "inf",
            "1,000",
            "-1,500",
            "1,000,000",
            "1.000,5",
            "1,5.0",
            "1.0.0",
        ];
        assert_eq!(
            invalid.map(|text| (text, offset_seconds(&source, text))),
            invalid.map(|text| (
                text,
                Err("Type the shift in milliseconds, like -30 or 12.5.")
            )),
        );
        assert_eq!(offset_seconds(&source, " "), Ok(Offset::ZERO));
        assert_eq!(
            offset_seconds(&source, " -30,5 "),
            Ok(Offset::from_seconds(-0.0305).unwrap())
        );
    }

    #[test]
    fn desktop_offset_ignores_hidden_text() {
        let offsets = [Source::Recording, Source::Songsterr]
            .map(|source| ["NaN", "250"].map(|text| offset_seconds(&source, text)));
        assert_eq!(offsets, [[Ok(Offset::ZERO); 2]; 2]);
    }
}
