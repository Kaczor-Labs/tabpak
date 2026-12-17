//! The edit list of an MP4 file's sound track: which of its decoded frames the file plays. Symphonia reads the list
//! but keeps every frame, so the lead-in an AAC encoder names there (1024 frames from ffmpeg) would play before
//! the song, as no other player does.

use std::io::{Read, Seek, SeekFrom};

/// The largest `moov` box read: its tables grow with the length of the song, a few megabytes for an hour.
const MOOV_LIMIT: u64 = 64 << 20;

/// A count of ticks of a timescale.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    ticks: u64,
    scale: u32,
}

impl Span {
    /// The frames at `rate`; a count past `usize` saturates, so a bogus lead-in cuts every frame and the decode fails.
    fn frames(self, rate: u32) -> usize {
        let scale = u128::from(self.scale);
        usize::try_from((u128::from(self.ticks) * u128::from(rate) + scale / 2) / scale)
            .unwrap_or(usize::MAX)
    }
}

/// The part of the sound track an MP4 file plays.
#[derive(Debug, PartialEq)]
pub(super) struct Edit {
    skip: Span,
    /// None: to the end.
    keep: Option<Span>,
}

impl Edit {
    /// The frames before the part played, at `rate`.
    pub fn skip(&self, rate: u32) -> usize {
        self.skip.frames(rate)
    }

    /// The frames played, at `rate`; None for all to the end.
    pub fn keep(&self, rate: u32) -> Option<usize> {
        self.keep.map(|span| span.frames(rate))
    }
}

/// The boxes in `data`, each with its type and its body.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let head = data.get(..8)?;
        let kind = head[4..8].try_into().ok()?;
        let (start, size) = match u32::from_be_bytes(head[..4].try_into().ok()?) {
            0 => (8, data.len()),
            1 => (
                16,
                usize::try_from(u64::from_be_bytes(data.get(8..16)?.try_into().ok()?)).ok()?,
            ),
            size => (8, size as usize),
        };
        let body = data.get(start..size)?;
        data = &data[size..];
        Some((kind, body))
    })
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).find(|(k, _)| k == kind).map(|(_, body)| body)
}

fn be_u32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn be_u64(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

/// Whether a full box's body is version 1 (64-bit fields); None for a version this reader does not know.
fn wide(body: &[u8]) -> Option<bool> {
    match body.first()? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// The timescale of an `mvhd` or `mdhd` body; None for a timescale of 0.
fn timescale(header: &[u8]) -> Option<u32> {
    be_u32(header, if wide(header)? { 20 } else { 12 }).filter(|&scale| scale > 0)
}

/// The edit of a `moov` body's first sound track: one edit at normal speed, or none.
fn sound_edit_in(moov: &[u8]) -> Option<Edit> {
    let movie_scale = timescale(child(moov, b"mvhd")?)?;
    let trak = boxes(moov)
        .filter(|(kind, _)| kind == b"trak")
        .map(|(_, body)| body)
        .find(|trak| {
            child(trak, b"mdia")
                .and_then(|mdia| child(mdia, b"hdlr"))
                .and_then(|hdlr| hdlr.get(8..12))
                == Some(b"soun")
        })?;
    let media_scale = timescale(child(child(trak, b"mdia")?, b"mdhd")?)?;
    let elst = child(child(trak, b"edts")?, b"elst")?;
    let wide = wide(elst)?;
    // one edit only: an empty edit (a pause) or a second one would need frames this reader does not make
    if be_u32(elst, 4)? != 1 {
        return None;
    }
    let (duration, media_time, rate) = if wide {
        (
            be_u64(elst, 8)?,
            be_u64(elst, 16)? as i64,
            be_u32(elst, 24)?,
        )
    } else {
        (
            u64::from(be_u32(elst, 8)?),
            i64::from(be_u32(elst, 12)? as i32),
            be_u32(elst, 16)?,
        )
    };
    if media_time < 0 || rate != 0x0001_0000 {
        return None;
    }
    Some(Edit {
        skip: Span {
            ticks: media_time as u64,
            scale: media_scale,
        },
        keep: (duration > 0).then_some(Span {
            ticks: duration,
            scale: movie_scale,
        }),
    })
}

/// The edit of an MP4 file's first sound track, read from the top-level boxes of `file`; None for any other file
/// and for an edit this reader leaves alone. Leaves `file` at its start.
pub(super) fn sound_edit(file: &mut (impl Read + Seek)) -> Option<Edit> {
    let found = find_moov(file).and_then(|moov| sound_edit_in(&moov));
    file.seek(SeekFrom::Start(0)).ok()?;
    found
}

fn find_moov(file: &mut (impl Read + Seek)) -> Option<Vec<u8>> {
    let end = file.seek(SeekFrom::End(0)).ok()?;
    let mut at = 0;
    let mut first = true;
    while end - at >= 8 {
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0; 16];
        file.read_exact(&mut head[..8]).ok()?;
        let kind: [u8; 4] = head[4..8].try_into().ok()?;
        if first && &kind != b"ftyp" {
            return None;
        }
        first = false;
        let (start, size) = match u32::from_be_bytes(head[..4].try_into().ok()?) {
            0 => (8, end - at),
            1 => {
                file.read_exact(&mut head[8..]).ok()?;
                (16, u64::from_be_bytes(head[8..].try_into().ok()?))
            }
            size => (8, u64::from(size)),
        };
        if size < start || size > end - at {
            return None;
        }
        if &kind == b"moov" {
            if size - start > MOOV_LIMIT {
                return None;
            }
            let mut body = vec![0; (size - start) as usize];
            file.read_exact(&mut body).ok()?;
            return Some(body);
        }
        at += size;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(body);
        out
    }

    /// A version 0 `mvhd` or `mdhd` body with this timescale.
    fn header(scale: u32) -> Vec<u8> {
        let mut body = vec![0; 12];
        body.extend(scale.to_be_bytes());
        body.extend([0; 8]);
        body
    }

    fn file(edits: &[(u32, i32)]) -> Vec<u8> {
        let mut elst = vec![0; 4];
        elst.extend((edits.len() as u32).to_be_bytes());
        for &(duration, media_time) in edits {
            elst.extend(duration.to_be_bytes());
            elst.extend(media_time.to_be_bytes());
            elst.extend(0x0001_0000u32.to_be_bytes());
        }
        let mut hdlr = vec![0; 8];
        hdlr.extend(b"soun");
        let mdia = [atom(b"mdhd", &header(48_000)), atom(b"hdlr", &hdlr)].concat();
        let trak = [atom(b"edts", &atom(b"elst", &elst)), atom(b"mdia", &mdia)].concat();
        let moov = [atom(b"mvhd", &header(1000)), atom(b"trak", &trak)].concat();
        [
            atom(b"ftyp", b"M4A "),
            atom(b"mdat", &[0; 32]),
            atom(b"moov", &moov),
        ]
        .concat()
    }

    fn read(bytes: Vec<u8>) -> Option<Edit> {
        let mut cursor = std::io::Cursor::new(bytes);
        let edit = sound_edit(&mut cursor);
        assert_eq!(cursor.position(), 0);
        edit
    }

    #[test]
    fn the_edit_names_the_lead_in_and_the_length_in_their_own_timescales() {
        // 2112 frames at 48 kHz of lead-in, then 2.5 seconds at the movie's 1000 ticks a second
        let edit = read(file(&[(2500, 2112)])).unwrap();
        assert_eq!(
            (edit.skip(48_000), edit.keep(48_000)),
            (2112, Some(120_000))
        );
        assert_eq!((edit.skip(24_000), edit.keep(24_000)), (1056, Some(60_000)));
        assert_eq!(read(file(&[(0, 1024)])).unwrap().keep(48_000), None);
    }

    #[test]
    fn version_1_boxes_and_64_bit_sizes_are_read() {
        let mut mvhd = vec![1, 0, 0, 0];
        mvhd.extend([0; 16]);
        mvhd.extend(1000u32.to_be_bytes());
        mvhd.extend([0; 8]);
        let mut mdhd = mvhd.clone();
        mdhd[20..24].copy_from_slice(&44_100u32.to_be_bytes());
        let mut elst = vec![1, 0, 0, 0];
        elst.extend(1u32.to_be_bytes());
        elst.extend(2000u64.to_be_bytes());
        elst.extend(2048u64.to_be_bytes());
        elst.extend(0x0001_0000u32.to_be_bytes());
        let mut hdlr = vec![0; 8];
        hdlr.extend(b"soun");
        let mdia = [atom(b"mdhd", &mdhd), atom(b"hdlr", &hdlr)].concat();
        let trak = [atom(b"edts", &atom(b"elst", &elst)), atom(b"mdia", &mdia)].concat();
        let moov = [atom(b"mvhd", &mvhd), atom(b"trak", &trak)].concat();
        // an mdat with a 64-bit size before the moov
        let mut mdat = 1u32.to_be_bytes().to_vec();
        mdat.extend(b"mdat");
        mdat.extend(24u64.to_be_bytes());
        mdat.extend([0; 8]);
        let edit = read([atom(b"ftyp", b"M4A "), mdat, atom(b"moov", &moov)].concat()).unwrap();
        assert_eq!((edit.skip(44_100), edit.keep(44_100)), (2048, Some(88_200)));
    }

    #[test]
    fn a_bogus_size_or_timescale_leaves_the_frames_alone() {
        // a 64-bit size that would wrap past the end of the file
        let mut huge = atom(b"ftyp", b"M4A ");
        huge.extend(1u32.to_be_bytes());
        huge.extend(b"free");
        huge.extend((u64::MAX - 11).to_be_bytes());
        assert_eq!(read(huge), None);
        let mut zero = file(&[(2500, 2112)]);
        let at = zero.windows(4).position(|w| w == b"mvhd").unwrap() + 4 + 12;
        zero[at..at + 4].fill(0);
        assert_eq!(read(zero), None);
        // a full box version this reader does not know
        let mut unknown = file(&[(2500, 2112)]);
        let at = unknown.windows(4).position(|w| w == b"elst").unwrap() + 4;
        unknown[at] = 2;
        assert_eq!(read(unknown), None);
        // a lead-in past the frames a usize counts cuts them all
        let span = Span {
            ticks: u64::MAX,
            scale: 1,
        };
        assert_eq!(span.frames(48_000), usize::MAX);
    }

    #[test]
    fn a_pause_or_a_second_edit_leaves_the_frames_alone() {
        assert_eq!(read(file(&[(500, -1), (2500, 0)])), None);
        assert_eq!(read(file(&[(1000, 0), (1000, 96_000)])), None);
        assert_eq!(read(b"OggS and the rest of a file".to_vec()), None);
    }
}
