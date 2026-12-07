use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Cursor, Seek, Write};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Arc, Mutex};

use symphonia::core::formats::TrackType;

use super::pool::{self, Halt, Halted, Job, Pool, Stop};
use super::{ENCODE_BLOCK, Envelope, PcmStream, VorbisWriter, probe, track_params};

pub(crate) struct PartAudio {
    pub starts: Vec<f64>,
    pub last_sound: f64,
    pub ogg: File,
}

pub(crate) struct StemMix {
    pub parts: BTreeMap<usize, PartAudio>,
    pub backing: Option<File>,
    pub full: File,
    pub seconds: f64,
}

pub(crate) enum MixError {
    Decode(String),
    Rates(BTreeSet<u32>),
    Empty,
    Encode(String),
    Write(String),
    Cancelled,
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    /// A part of its own in the pack.
    Picked,
    /// Backing the song lists: a stem that won't decode fails the mix.
    Listed,
    /// Backing the song doesn't list: a stem that won't decode is left out.
    Unlisted,
}

struct Source {
    index: usize,
    role: Role,
    bytes: Arc<[u8]>,
    rate: u32,
    channels: usize,
}

impl Source {
    fn new(index: usize, role: Role, bytes: Vec<u8>) -> Result<Self, String> {
        let bytes = Arc::<[u8]>::from(bytes);
        let format = probe(Box::new(Cursor::new(bytes.clone())), "opus")?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or("no audio track")?;
        let params = track_params(track)?;
        let rate = params
            .sample_rate
            .filter(|&rate| rate > 0)
            .ok_or("no sample rate")?;
        let channels = params
            .channels
            .as_ref()
            .map(|channels| channels.count())
            .filter(|&count| count > 0)
            .ok_or("no audio channels")?;
        Ok(Self {
            index,
            role,
            bytes,
            rate,
            channels,
        })
    }

    /// The stem's next block, and the decoder to read on with.
    fn read(&self, decoder: Decoder) -> Result<(Decoder, Block), String> {
        let mut decoder = match decoder {
            Decoder::Open(decoder) => decoder,
            _ => Box::new(StemDecoder {
                stream: PcmStream::open(Box::new(Cursor::new(self.bytes.clone())), "opus")?,
                rate: self.rate,
                channels: self.channels,
                at: 0,
            }),
        };
        let mut block = Block::default();
        for channel in &mut block.channels[..self.channels.min(2)] {
            channel.reserve_exact(ENCODE_BLOCK);
        }
        let ended = decoder.read_block(&mut block)?;
        let decoder = if ended {
            Decoder::Ended
        } else {
            Decoder::Open(decoder)
        };
        Ok((decoder, block))
    }
}

enum Failure {
    Decode(usize, String),
    Encode(String),
    Write(String),
}

impl Failure {
    fn write(error: io::Error) -> Self {
        Self::Write(error.to_string())
    }
}

impl From<Halt<Failure>> for MixError {
    fn from(halt: Halt<Failure>) -> Self {
        match halt {
            Halt::Failed(Failure::Decode(_, error)) => Self::Decode(error),
            Halt::Failed(Failure::Encode(error)) | Halt::Broken(error) => Self::Encode(error),
            Halt::Failed(Failure::Write(error)) => Self::Write(error),
            Halt::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Default)]
struct Block {
    channels: [Vec<f32>; 2],
}

impl Block {
    fn frames(&self) -> usize {
        self.channels[0].len()
    }

    fn add(&mut self, block: &Self, channels: usize) {
        for (c, out) in self.channels.iter_mut().enumerate() {
            let channel = &block.channels[c.min(channels - 1)];
            if out.len() < channel.len() {
                out.resize(channel.len(), 0.0);
            }
            for (out, sample) in out.iter_mut().zip(channel) {
                *out += sample;
            }
        }
    }
}

enum Decoder {
    Pending,
    Open(Box<StemDecoder>),
    Ended,
}

struct StemDecoder {
    stream: PcmStream,
    rate: u32,
    channels: usize,
    at: usize,
}

impl StemDecoder {
    /// Fill `block` up to `ENCODE_BLOCK` frames, mono on the left: true when the stem ends first.
    fn read_block(&mut self, block: &mut Block) -> Result<bool, String> {
        while block.frames() < ENCODE_BLOCK {
            if self.at == self.stream.frames().len() {
                if !self.stream.advance()? {
                    return Ok(true);
                }
                if self.stream.spec() != (self.rate, self.channels) {
                    return Err("audio format changed while decoding".into());
                }
                self.at = 0;
            }
            let need = (ENCODE_BLOCK - block.frames()) * self.channels;
            let samples = self.stream.frames();
            let end = (self.at + need).min(samples.len());
            let samples = &samples[self.at..end];
            let [left, right] = &mut block.channels;
            if self.channels == 1 {
                left.extend_from_slice(samples);
            } else {
                for frame in samples.chunks_exact(self.channels) {
                    left.push(frame[0]);
                    right.push(frame[1]);
                }
            }
            self.at = end;
        }
        Ok(false)
    }
}

/// One read through every stem, a block of each at a time.
struct Pass<'a> {
    sources: &'a [Source],
    decoders: Vec<Decoder>,
}

impl<'a> Pass<'a> {
    fn new(sources: &'a [Source]) -> Self {
        Self {
            sources,
            decoders: sources.iter().map(|_| Decoder::Pending).collect(),
        }
    }

    /// The next block of each stem that has one, in source order; None once every stem has ended.
    fn read_round<S: 'a>(
        &mut self,
        pool: &Pool<'a, S, Failure>,
    ) -> Result<Option<Vec<(usize, Block)>>, Halted> {
        let sources = self.sources;
        let jobs = self
            .decoders
            .iter_mut()
            .enumerate()
            .filter_map(|(at, slot)| {
                let decoder = std::mem::replace(slot, Decoder::Ended);
                if let Decoder::Ended = decoder {
                    return None;
                }
                let source = &sources[at];
                let job: Job<'a, S, _, Failure> = Box::new(move |_| {
                    source
                        .read(decoder)
                        .map(|(decoder, block)| (at, decoder, block))
                        .map_err(|error| Failure::Decode(at, error))
                });
                Some((at, job))
            });
        let mut blocks = Vec::new();
        for (at, decoder, block) in pool.batch(jobs)? {
            self.decoders[at] = decoder;
            if block.frames() > 0 {
                blocks.push((at, block));
            }
        }
        Ok((!blocks.is_empty()).then_some(blocks))
    }
}

struct Analysis {
    envelopes: Vec<Option<Envelope>>,
    frames: u64,
    gain: f32,
}

fn analyze<'a>(
    pool: &Pool<'a, (), Failure>,
    sources: &'a [Source],
    rate: u32,
) -> Result<Analysis, Halted> {
    let mut envelopes: Vec<_> = sources
        .iter()
        .map(|s| (s.role == Role::Picked).then(|| Envelope::new(rate)))
        .collect();
    let mut pass = Pass::new(sources);
    let (mut frames, mut peak) = (0, 0.0f32);
    while let Some(blocks) = pass.read_round(pool)? {
        let mut full = Block::default();
        for (at, block) in blocks {
            let channels = sources[at].channels.min(2);
            full.add(&block, channels);
            if let Some(envelope) = &mut envelopes[at] {
                envelope.push(&block.channels[..channels]);
            }
        }
        frames += full.frames() as u64;
        peak = full
            .channels
            .iter()
            .flatten()
            .fold(peak, |m, x| m.max(x.abs()));
    }
    Ok(Analysis {
        envelopes,
        frames,
        gain: if peak > 0.98 { 0.98 / peak } else { 1.0 },
    })
}

const ENCODED_LIMIT: usize = 128 * 1024 * 1024;

struct Encoded<'a> {
    file: File,
    total: &'a Mutex<usize>,
    stop: &'a Stop<Failure>,
}

impl Write for Encoded<'_> {
    fn write(&mut self, block: &[u8]) -> io::Result<usize> {
        if self.stop.stopped() {
            return Err(io::Error::other("stem processing was cancelled"));
        }
        {
            let mut total = self.total.lock().unwrap();
            *total = total
                .checked_add(block.len())
                .filter(|&next| next <= ENCODED_LIMIT)
                .ok_or_else(|| io::Error::other("encoded stems exceed the 128 MiB song limit"))?;
        }
        self.file
            .write_all(block)
            .inspect_err(|error| {
                self.stop
                    .fail(Halt::Failed(Failure::Write(error.to_string())));
            })
            .map(|()| block.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[derive(Clone, Copy)]
struct Stream {
    id: usize,
    channels: usize,
}

/// A lane's Vorbis writers by stream id. Each stream's jobs go to the lane of its id, where its writer stays.
type Writers<'a> = BTreeMap<usize, VorbisWriter<Encoded<'a>>>;

/// Where the encoded streams go.
struct Output<'a> {
    rate: u32,
    scratch: &'a Path,
    total: Mutex<usize>,
    stop: &'a Stop<Failure>,
}

impl<'a> Output<'a> {
    fn writer(&'a self, stream: Stream) -> Result<VorbisWriter<Encoded<'a>>, Failure> {
        let file = tempfile::tempfile_in(self.scratch).map_err(Failure::write)?;
        let sink = Encoded {
            file,
            total: &self.total,
            stop: self.stop,
        };
        VorbisWriter::new(self.rate, stream.channels, sink).map_err(Failure::Encode)
    }

    /// Scale `block` by `gain` and add it to the stream.
    fn encode(
        &'a self,
        stream: Stream,
        mut block: Block,
        gain: f32,
    ) -> (usize, Job<'a, Writers<'a>, (), Failure>) {
        let job: Job<'a, Writers<'a>, (), Failure> = Box::new(move |writers| {
            if block.frames() == 0 {
                return Ok(());
            }
            let writer = match writers.entry(stream.id) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(self.writer(stream)?),
            };
            block
                .channels
                .iter_mut()
                .flatten()
                .for_each(|sample| *sample *= gain);
            let channels: Vec<&[f32]> = block.channels[..stream.channels]
                .iter()
                .map(Vec::as_slice)
                .collect();
            writer.push(&channels).map_err(Failure::Encode)
        });
        (stream.id, job)
    }

    /// End the stream: its file, from the start.
    fn finish(&'a self, stream: Stream) -> (usize, Job<'a, Writers<'a>, (usize, File), Failure>) {
        let job: Job<'a, Writers<'a>, _, Failure> = Box::new(move |writers| {
            let writer = match writers.remove(&stream.id) {
                Some(writer) => writer,
                None => self.writer(stream)?,
            };
            let (mut sink, _) = writer.finish().map_err(Failure::Encode)?;
            sink.file.rewind().map_err(Failure::write)?;
            Ok((stream.id, sink.file))
        });
        (stream.id, job)
    }
}

fn encode<'a>(
    pool: &Pool<'a, Writers<'a>, Failure>,
    sources: &'a [Source],
    output: &'a Output<'a>,
    analysis: Analysis,
) -> Result<StemMix, Halted> {
    let full = Stream { id: 0, channels: 2 };
    let backing = Stream { id: 1, channels: 2 };
    let has_backing = sources.iter().any(|s| s.role != Role::Picked);
    let mut id = 1;
    let parts: Vec<Option<Stream>> = sources
        .iter()
        .map(|source| {
            (source.role == Role::Picked).then(|| {
                id += 1;
                Stream {
                    id,
                    channels: source.channels.min(2),
                }
            })
        })
        .collect();
    let gain = analysis.gain;
    let mut pass = Pass::new(sources);
    while let Some(blocks) = pass.read_round(pool)? {
        let (mut full_block, mut backing_block) = (Block::default(), Block::default());
        let mut jobs = Vec::new();
        for (at, block) in blocks {
            let channels = sources[at].channels.min(2);
            full_block.add(&block, channels);
            match parts[at] {
                Some(part) => jobs.push(output.encode(part, block, gain)),
                None => backing_block.add(&block, channels),
            }
        }
        jobs.push(output.encode(full, full_block, gain));
        if has_backing {
            jobs.push(output.encode(backing, backing_block, gain));
        }
        pool.batch(jobs)?;
    }
    let streams = [Some(full), has_backing.then_some(backing)]
        .into_iter()
        .chain(parts.iter().copied())
        .flatten();
    let mut files: BTreeMap<usize, File> = pool
        .batch(streams.map(|stream| output.finish(stream)))?
        .into_iter()
        .collect();
    let parts = sources
        .iter()
        .zip(parts)
        .zip(analysis.envelopes)
        .filter_map(|((source, part), envelope)| {
            let (part, envelope) = part.zip(envelope)?;
            let (starts, last_sound) = envelope.onsets();
            Some((
                source.index,
                PartAudio {
                    starts,
                    last_sound,
                    ogg: files.remove(&part.id).unwrap(),
                },
            ))
        })
        .collect();
    Ok(StemMix {
        parts,
        backing: files.remove(&backing.id),
        full: files.remove(&full.id).unwrap(),
        seconds: analysis.frames as f64 / f64::from(output.rate),
    })
}

/// Mix Songsterr's stems: each picked part on its own, the rest as backing, and everything as the full mix, all at
/// the one gain that keeps the full mix under 0.98.
pub(crate) fn mix(
    stems: Vec<(usize, Vec<u8>)>,
    is_listed: impl Fn(usize) -> bool,
    picked: &[usize],
    scratch: &Path,
    workers: NonZeroUsize,
    cancelled: &dyn Fn() -> bool,
) -> Result<StemMix, MixError> {
    let mut sources = Vec::new();
    for (index, bytes) in stems {
        let role = if picked.contains(&index) {
            Role::Picked
        } else if is_listed(index) {
            Role::Listed
        } else {
            Role::Unlisted
        };
        match Source::new(index, role, bytes) {
            Ok(source) => sources.push(source),
            Err(error) if role != Role::Unlisted => return Err(MixError::Decode(error)),
            Err(_) => {}
        }
    }
    sources.sort_by_key(|s| s.index);
    loop {
        let rates: BTreeSet<_> = sources.iter().map(|s| s.rate).collect();
        let rate = *rates.first().ok_or(MixError::Empty)?;
        if rates.len() > 1 {
            return Err(MixError::Rates(rates));
        }
        let stop = Stop::default();
        let analysis = match pool::run(
            workers,
            &stop,
            cancelled,
            || (),
            |pool| analyze(pool, &sources, rate),
        ) {
            Ok(analysis) => analysis,
            Err(Halt::Failed(Failure::Decode(at, _))) if sources[at].role == Role::Unlisted => {
                // A failed unlisted stem may already have added to the peak.
                sources.remove(at);
                continue;
            }
            Err(halt) => return Err(halt.into()),
        };
        let stop = Stop::default();
        let output = Output {
            rate,
            scratch,
            total: Mutex::new(0),
            stop: &stop,
        };
        return pool::run(workers, &stop, cancelled, Writers::new, |pool| {
            let mix = encode(pool, &sources, &output, analysis)?;
            pool.check_cancelled()?;
            Ok(mix)
        })
        .map_err(MixError::from);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_stems_share_one_limit_including_final_writes() {
        let total = Mutex::new(ENCODED_LIMIT - 3);
        let stop = Stop::default();
        let sink = || Encoded {
            file: tempfile::tempfile().unwrap(),
            total: &total,
            stop: &stop,
        };
        let mut first = sink();
        let mut second = sink();
        first.write_all(&[0, 0]).unwrap();
        assert!(second.write_all(&[0, 0]).is_err());
        assert_eq!(second.file.stream_position().unwrap(), 0);
        second.write_all(&[0]).unwrap();
        assert!(first.write_all(&[0]).is_err());
    }
}
