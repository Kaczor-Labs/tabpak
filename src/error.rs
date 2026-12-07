//! What went wrong, told to the player: what failed, then what to do next.

use std::fmt;

/// An error for the player. `summary` says what failed; `guidance`, which may be empty, what to do next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub summary: String,
    pub guidance: String,
}

impl Error {
    pub fn new(summary: impl Into<String>, guidance: impl Into<String>) -> Error {
        Error {
            summary: summary.into(),
            guidance: guidance.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.guidance.is_empty() {
            f.write_str(&self.summary)
        } else {
            write!(f, "{} {}", self.summary, self.guidance)
        }
    }
}

impl std::error::Error for Error {}
