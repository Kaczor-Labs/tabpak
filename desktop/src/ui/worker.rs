//! The work done off the window's thread: searches, songs loading, conversions and reading the songs folder.

use eframe::egui;

use tabpak::convert::{self, Done, Request, Step};
use tabpak::error::Error;
use tabpak::feedpak::{self, Saved};
use tabpak::http::Http;
use tabpak::song::{self, Song};
use tabpak::songsterr::{self, SearchHit};
use tabpak::{cover, host};

use super::stage::offset_seconds;
use super::{App, Job, Stage};

/// A loaded song and its cover picture as JPEG bytes, if it has one.
type SongWithCover = (Song, Option<Vec<u8>>);

pub(super) enum Msg {
    Hits(u64, Result<Vec<SearchHit>, Error>),
    Song(u64, Box<Result<SongWithCover, Error>>),
    Step(u64, Step, f32),
    Done(u64, Box<Result<Done, Error>>),
    Saved(Vec<Saved>),
}

impl App {
    /// Read the songs folder again, off the window's thread.
    pub fn refresh_saved(&self, ctx: &egui::Context) {
        let (tx, dir, ctx) = (self.tx.clone(), self.prefs.songs_dir.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Saved(feedpak::list_saved(&dir)));
            ctx.request_repaint();
        });
    }

    /// Load a song: a conversion of the song before keeps going, but its answers no longer count.
    pub(super) fn load(&mut self, ctx: &egui::Context, song_id: u64) {
        self.ticket += 1;
        self.stage = Stage::Loading;
        let (tx, ticket, ctx) = (self.tx.clone(), self.ticket, ctx.clone());
        std::thread::spawn(move || {
            let found = song::load_song(song_id, &Http).map(|song| {
                let cover = cover::fetch(song.videos().iter().map(|v| &v.id), &Http);
                (song, cover)
            });
            let _ = tx.send(Msg::Song(ticket, Box::new(found)));
            ctx.request_repaint();
        });
    }

    pub(super) fn search(&mut self, ctx: &egui::Context, words: String) {
        self.ticket += 1;
        self.stage = Stage::Searching;
        let (tx, ticket, ctx) = (self.tx.clone(), self.ticket, ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Hits(ticket, songsterr::search(&words, &Http)));
            ctx.request_repaint();
        });
    }

    /// Convert the song on stage with the parts and the sound picked.
    pub(super) fn start(&mut self, ctx: &egui::Context) {
        let Stage::Song(loaded) = &mut self.stage else {
            return;
        };
        let Some(source) = self.prefs.sound.source(loaded.file.as_ref()) else {
            return;
        };
        let offset = match offset_seconds(&source, &loaded.offset_ms) {
            Ok(offset) => offset,
            Err(error) => {
                loaded.job = Job::Failed(Error::new(error, ""));
                return;
            }
        };
        let parts = loaded
            .song
            .parts
            .iter()
            .zip(&loaded.picked)
            .filter(|(_, on)| **on)
            .map(|(p, _)| p.index)
            .collect();
        let mut req = Request::new(parts, source, self.prefs.songs_dir.clone());
        req.offset = offset;
        req.workers = host::stem_workers();
        let song = loaded.song.clone();
        let Some(ticket) = self.begin_job() else {
            return;
        };
        self.problem = self.prefs.save().err();
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let done = convert::convert(&song, &req, &Http, &mut |step, fraction| {
                let _ = tx.send(Msg::Step(ticket, step, fraction));
                ctx.request_repaint();
            });
            let _ = tx.send(Msg::Done(ticket, Box::new(done)));
            ctx.request_repaint();
        });
    }

    pub(super) fn take_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Hits(ticket, found) if ticket == self.ticket => {
                    self.stage = match found {
                        Ok(hits) => Stage::Hits(hits),
                        Err(e) => Stage::Failed(e),
                    }
                }
                Msg::Song(ticket, found) if ticket == self.ticket => match *found {
                    Ok((song, cover)) => {
                        let kind = songsterr::instrument_in_link(&self.asked);
                        self.show_song(song, cover, kind);
                    }
                    Err(e) => self.stage = Stage::Failed(e),
                },
                Msg::Hits(..) | Msg::Song(..) => {}
                Msg::Step(ticket, new_step, new_fraction) => {
                    if let Stage::Song(loaded) = &mut self.stage
                        && let Job::Running {
                            ticket: running,
                            step,
                            fraction,
                        } = &mut loaded.job
                        && *running == ticket
                    {
                        *step = new_step;
                        *fraction = new_fraction;
                    }
                }
                Msg::Done(ticket, done) => {
                    if let Stage::Song(loaded) = &mut self.stage
                        && matches!(loaded.job, Job::Running { ticket: running, .. } if running == ticket)
                    {
                        loaded.job = match *done {
                            Ok(done) => Job::Done(Box::new(done)),
                            Err(e) => Job::Failed(e),
                        };
                    }
                    self.refresh_saved(ctx);
                }
                Msg::Saved(saved) => {
                    self.covers
                        .retain(|path, _| saved.iter().any(|s| &s.path == path));
                    self.saved = saved;
                }
            }
        }
    }
}
