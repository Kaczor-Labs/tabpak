//! The window, drawn with quickRS's own look (qrs-ui: its theme, cards, keys and type) so the two sit side by
//! side as one program: a sidebar with the songs already made, a field for the link, the song's card.

mod drawing;
mod prefs;
mod sidebar;
mod stage;
mod worker;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use eframe::egui::{self, Rect, Sense, pos2, vec2};
use qrs_ui::icons::{self, Icon};
use qrs_ui::paint::{self, Fill};
use qrs_ui::text;
use qrs_ui::theme::{self, ThemeName, t};
use qrs_ui::widgets::{self, ButtonStyle};

use tabpak::convert::{Done, Step};
use tabpak::domain::Kind;
use tabpak::error::Error;
use tabpak::feedpak::Saved;
use tabpak::host;
use tabpak::song::Song;
use tabpak::songsterr::{self, SearchHit};

use crate::quickrs;

use drawing::{line, notice};
use worker::Msg;

pub use drawing::window_icon;
pub use prefs::{Prefs, SoundChoice};

pub const SIZE: [f32; 2] = [1180.0, 760.0];
pub const MIN_SIZE: [f32; 2] = [1040.0, 700.0];
const PAD: f32 = 28.0;
const SIDE: f32 = 270.0;

/// The theme quickRS is set to on this computer, so the two windows match.
fn quickrs_theme() -> ThemeName {
    quickrs::theme()
        .as_deref()
        .map(ThemeName::parse)
        .unwrap_or(ThemeName::Midnight)
}

/// quickRS's fonts and theme, in place before the context's first frame.
fn install_look(ctx: &egui::Context) {
    text::install(ctx);
    theme::set_theme(quickrs_theme());
    ctx.all_styles_mut(|s| {
        s.visuals.selection.bg_fill = t().accent.gamma_multiply(0.45);
        s.visuals.selection.stroke.color = t().text;
        s.visuals.text_cursor.stroke.color = t().accent;
    });
}

/// The song on stage, with what the player set for it.
struct Loaded {
    song: Song,
    /// How long the song lasts in seconds, and whether a recording's sync says so rather than the tab's tempo.
    length: (f64, bool),
    /// How many measures the recording is synced at; None without a synced recording.
    synced: Option<usize>,
    /// The sound for this song: the one remembered, unless the song has no recording to take it from.
    sound: SoundChoice,
    picked: Vec<bool>,
    cover_jpeg: Option<Vec<u8>>,
    cover: Option<egui::TextureHandle>,
    /// The player's own audio file, for that sound.
    file: Option<PathBuf>,
    /// How far to shift the notes on the player's file, as typed.
    offset_ms: String,
    /// How far a long parts list is scrolled.
    parts_scroll: f32,
    job: Job,
}

enum Stage {
    Empty,
    Searching,
    Hits(Vec<SearchHit>),
    Loading,
    Song(Box<Loaded>),
    Failed(Error),
}

enum Job {
    Idle,
    /// Converting: only answers with `ticket` count, so a conversion left behind can't answer for this one.
    Running {
        ticket: u64,
        step: Step,
        fraction: f32,
    },
    Done(Box<Done>),
    Failed(Error),
}

/// What the window shows, set in one go: tests and screenshots draw it without the network.
#[derive(Default)]
pub struct Scene {
    /// The field's text, as typed and answered.
    pub query: String,
    pub sound: SoundChoice,
    /// The songs the sidebar lists.
    pub saved: Vec<Saved>,
    pub stage: Shown,
}

/// The stage of a `Scene`.
#[derive(Default)]
pub enum Shown {
    #[default]
    Empty,
    Hits(Vec<SearchHit>),
    Failed(Error),
    Song {
        song: Box<Song>,
        cover: Option<Vec<u8>>,
        /// The parts picked: those of this kind, else all.
        kind: Option<Kind>,
        job: Option<Progress>,
    },
}

/// The conversion of a `Scene`'s song.
pub enum Progress {
    Running(Step, f32),
    Done(Done),
}

pub struct App {
    prefs: Prefs,
    query: String,
    /// The text the stage below the field answers.
    asked: String,
    /// When the field last changed, for searching once the typing pauses.
    typed_at: f64,
    stage: Stage,
    /// Whether yt-dlp is there to fetch recordings.
    has_ytdlp: bool,
    logo: Option<egui::TextureHandle>,
    saved: Vec<Saved>,
    covers: HashMap<PathBuf, egui::TextureHandle>,
    quickrs_knows: Option<bool>,
    /// What last went wrong with a file, a folder or quickRS, until the next try.
    problem: Option<Error>,
    /// Only the newest search or load may answer.
    ticket: u64,
    /// The newest conversion's ticket.
    job_ticket: u64,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl App {
    /// The window's state; quickRS's look goes into `ctx` before its first frame.
    pub fn new(ctx: &egui::Context, prefs: Prefs) -> App {
        install_look(ctx);
        let (tx, rx) = mpsc::channel();
        App {
            quickrs_knows: quickrs::knows(&prefs.songs_dir),
            prefs,
            query: String::new(),
            asked: String::new(),
            typed_at: 0.0,
            stage: Stage::Empty,
            has_ytdlp: host::find_tool("yt-dlp").is_some(),
            logo: None,
            saved: Vec::new(),
            covers: HashMap::new(),
            problem: None,
            ticket: 0,
            job_ticket: 0,
            tx,
            rx,
        }
    }

    /// Show `scene` as if it had been typed and answered.
    pub fn set_scene(&mut self, scene: Scene) {
        self.query.clone_from(&scene.query);
        self.asked = scene.query;
        self.saved = scene.saved;
        self.prefs.sound = scene.sound;
        match scene.stage {
            Shown::Empty => self.stage = Stage::Empty,
            Shown::Hits(hits) => self.stage = Stage::Hits(hits),
            Shown::Failed(error) => self.stage = Stage::Failed(error),
            Shown::Song {
                song,
                cover,
                kind,
                job,
            } => {
                self.show_song(*song, cover, kind);
                let job = match job {
                    None => Job::Idle,
                    Some(Progress::Running(step, fraction)) => {
                        self.job_ticket += 1;
                        Job::Running {
                            ticket: self.job_ticket,
                            step,
                            fraction,
                        }
                    }
                    Some(Progress::Done(done)) => Job::Done(Box::new(done)),
                };
                if let Stage::Song(loaded) = &mut self.stage {
                    loaded.job = job;
                }
            }
        }
    }

    /// Put a song on the stage with its parts of `kind` picked, else all.
    fn show_song(&mut self, song: Song, cover: Option<Vec<u8>>, kind: Option<Kind>) {
        let on = song.parts_of(kind);
        let picked = song.parts.iter().map(|p| on.contains(&p.index)).collect();
        let sound = if song.videos().is_empty()
            && self.prefs.sound == SoundChoice::Recording
            && song.has_songsterr_sound()
        {
            SoundChoice::Songsterr
        } else {
            self.prefs.sound
        };
        self.stage = Stage::Song(Box::new(Loaded {
            length: song.length(),
            synced: song.sync_summary(),
            sound,
            song,
            picked,
            cover_jpeg: cover,
            cover: None,
            file: None,
            offset_ms: String::new(),
            parts_scroll: 0.0,
            job: Job::Idle,
        }));
    }

    /// Mark the song on stage as converting: the ticket its answers carry.
    fn begin_job(&mut self) -> Option<u64> {
        let Stage::Song(loaded) = &mut self.stage else {
            return None;
        };
        self.job_ticket += 1;
        loaded.job = Job::Running {
            ticket: self.job_ticket,
            step: Step::Audio,
            fraction: 0.0,
        };
        Some(self.job_ticket)
    }

    /// Act on what the field holds: a link loads its song, words search.
    fn ask(&mut self, ctx: &egui::Context) {
        let text = self.query.trim().to_string();
        self.asked = text.clone();
        if text.is_empty() {
            self.ticket += 1;
            self.stage = Stage::Empty;
        } else if let Some(id) = songsterr::song_id_of(&text) {
            self.load(ctx, id);
        } else if text.chars().count() >= 3 {
            self.search(ctx, text);
        }
    }

    pub fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.take_messages(&ctx);
        let th = t();
        let full = ctx.content_rect();
        let p = ui.painter().clone();
        p.rect_filled(full, 0.0, th.base);

        let side = Rect::from_min_size(
            full.min + vec2(PAD, PAD),
            vec2(SIDE, full.height() - 2.0 * PAD),
        );
        let main = Rect::from_min_max(
            pos2(side.max.x + 32.0, full.min.y + PAD),
            full.max - vec2(PAD, PAD),
        );
        self.sidebar(ui, &p, side);

        // the title and the field
        let (x0, w) = (main.min.x, main.width());
        let mut y = main.min.y + 4.0;
        line(
            &p,
            "Add a song from Songsterr",
            pos2(x0, y),
            28.0,
            800,
            th.text,
            w,
        );
        y += 50.0;
        let paste_w = widgets::button_width(&ctx, "Paste", "Ctrl V", 14.0, false) + 20.0;
        let field = Rect::from_min_size(pos2(x0, y), vec2(w - paste_w - 14.0, 52.0));
        paint::inset(&p, field, Some(26.0), 3.0, Fill::Base);
        icons::icon(
            &p,
            Icon::Search,
            pos2(field.min.x + 28.0, field.center().y),
            16.0,
            th.caption,
        );
        let edit = egui::TextEdit::singleline(&mut self.query)
            .id(egui::Id::new("query"))
            .frame(egui::Frame::NONE)
            .font(egui::FontId::new(15.0, text::family(500)))
            .text_color(th.text)
            .hint_text(
                egui::RichText::new("Paste a Songsterr link, or type a song or artist")
                    .color(th.caption),
            )
            .desired_width(field.width() - 76.0);
        let answer = ui.put(
            Rect::from_min_size(
                pos2(field.min.x + 50.0, field.center().y - 11.0),
                vec2(field.width() - 76.0, 22.0),
            ),
            edit,
        );
        let now = ctx.input(|i| i.time);
        if answer.changed() {
            self.typed_at = now;
        }
        let entered = answer.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let paste = Rect::from_min_size(pos2(field.max.x + 14.0, y), vec2(paste_w, 52.0));
        let pasted = if ctx.memory(|m| m.focused().is_none()) {
            ctx.input(|i| {
                i.events.iter().find_map(|e| {
                    if let egui::Event::Paste(text) = e {
                        Some(text.clone())
                    } else {
                        None
                    }
                })
            })
        } else {
            None
        };
        let clicked = widgets::button(
            ui,
            paste,
            "paste",
            "Paste",
            "Ctrl V",
            ButtonStyle {
                r: Some(26.0),
                ..ButtonStyle::default()
            },
        )
        .clicked();
        let clip = pasted.or_else(|| {
            if clicked {
                arboard::Clipboard::new()
                    .and_then(|mut c| c.get_text())
                    .ok()
            } else {
                None
            }
        });
        if let Some(clip) = clip {
            self.query = clip.trim().to_string();
            self.ask(&ctx);
        }
        let pending = self.query.trim() != self.asked;
        if pending {
            let link = songsterr::song_id_of(&self.query).is_some();
            if entered || link || now - self.typed_at > 0.45 {
                self.ask(&ctx);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }
        }
        y += 52.0 + 22.0;

        let stage = Rect::from_min_max(pos2(x0, y), main.max);
        paint::card(&p, stage, 30.0, false);
        let inner = stage.shrink(26.0);
        match &self.stage {
            Stage::Empty => self.empty(&p, inner),
            Stage::Searching => notice(
                &p,
                inner,
                Icon::Search,
                th.accent,
                "Looking on Songsterr\u{2026}",
                "",
            ),
            Stage::Loading => notice(
                &p,
                inner,
                Icon::Music,
                th.accent,
                "Reading the tab\u{2026}",
                "Every guitar and bass part, and the videos synced to it.",
            ),
            Stage::Failed(error) => {
                notice(&p, inner, Icon::X, th.miss, &error.summary, &error.guidance)
            }
            Stage::Hits(_) => self.hits(ui, &p, inner),
            Stage::Song(_) => self.song(ui, &p, inner),
        }
        let _ = ui.allocate_rect(full, Sense::hover());
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        let c = t().base;
        [
            c.r() as f32 / 255.0,
            c.g() as f32 / 255.0,
            c.b() as f32 / 255.0,
            1.0,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song() -> Song {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/song.json")).unwrap();
        let tracks = fixture["tracks"].as_array().unwrap().clone();
        tabpak::song::song_from(&fixture["meta"], tracks, Vec::new()).unwrap()
    }

    fn job(app: &App) -> &Job {
        let Stage::Song(loaded) = &app.stage else {
            panic!("a song is on the stage");
        };
        &loaded.job
    }

    fn loaded(app: &mut App) -> &mut Loaded {
        let Stage::Song(loaded) = &mut app.stage else {
            panic!("a song is on the stage");
        };
        loaded
    }

    #[test]
    fn a_song_without_a_video_plays_songsterr_sound_but_the_remembered_sound_stays() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Prefs::default());
        app.show_song(song(), None, None); // the fixture has Songsterr's sound and no video
        assert_eq!(loaded(&mut app).sound, SoundChoice::Songsterr);
        assert_eq!(app.prefs.sound, SoundChoice::Recording);
    }

    #[test]
    fn convert_waits_for_a_video_and_an_offset_it_can_read() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Prefs::default());
        app.show_song(song(), None, None);
        let loaded = loaded(&mut app);
        loaded.sound = SoundChoice::Recording;
        assert_eq!(
            loaded.ready(true),
            Err("No recording is synced to this tab: pick another sound")
        );
        loaded.sound = SoundChoice::File;
        loaded.file = Some(PathBuf::from("song.m4a"));
        loaded.offset_ms = "1,000".into();
        assert_eq!(
            loaded.ready(true),
            Err("Type the shift in milliseconds, like -30 or 12.5.")
        );
        loaded.offset_ms = "-30".into();
        assert_eq!(loaded.ready(true), Ok(()));
    }

    #[test]
    fn a_change_forgets_a_finished_conversion_but_not_one_under_way() {
        let mut failed = Job::Failed(Error::new("old", ""));
        failed.forget_result();
        assert!(matches!(failed, Job::Idle));
        let mut running = Job::Running {
            ticket: 1,
            step: Step::Audio,
            fraction: 0.5,
        };
        running.forget_result();
        assert!(matches!(running, Job::Running { .. }));
    }

    #[test]
    fn a_conversion_left_behind_does_not_answer_for_the_next_one() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Prefs::default());
        app.show_song(song(), None, None);
        let first = app.begin_job().unwrap();
        app.show_song(song(), None, None); // another song loads while the first still converts
        let second = app.begin_job().unwrap();
        app.tx.send(Msg::Step(first, Step::Pack, 0.5)).unwrap();
        app.tx
            .send(Msg::Done(first, Box::new(Err(Error::new("first", "")))))
            .unwrap();
        app.take_messages(&ctx);
        assert!(matches!(
            job(&app),
            Job::Running {
                step: Step::Audio,
                ..
            }
        ));
        app.tx
            .send(Msg::Done(second, Box::new(Err(Error::new("second", "")))))
            .unwrap();
        app.take_messages(&ctx);
        assert!(matches!(job(&app), Job::Failed(e) if e.summary == "second"));
    }
}
