//! A tab track to a feedpak chart: measures in playing order, each placed in time by the sync points, then
//! notes, chords, hand positions and the song's beat grid.

use crate::error::Error;

mod frac;
mod notes;
#[cfg(test)]
mod tests;
mod timeline;
mod timing;
mod tuning;

pub use notes::{
    Anchor, Bend, Chart, Chord, Handshape, Harmonic, Legato, Marks, Note, Pick, Slide, Template,
};
pub use timeline::{density, section_marks, timeline};
pub use timing::{Slot, TimingGrid, play_order, slot_times};
pub use tuning::{tuning_name, tuning_offsets};

/// Beat durations that add up past what tabpak counts exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DurationOverflow;

impl From<DurationOverflow> for Error {
    fn from(_: DurationOverflow) -> Error {
        Error::new(
            "The beat durations exceed the supported range.",
            "Check the beat durations and try again.",
        )
    }
}

/// Round to a number of decimal places by the value's exact decimal expansion, so a time that sits half a
/// millisecond between two others lands the same way everywhere.
fn round_to(x: f64, places: usize) -> f64 {
    format!("{x:.places$}").parse().unwrap_or(x)
}

fn round3(x: f64) -> f64 {
    round_to(x, 3)
}
