use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Cursor, Write};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::{
    ENCODE_BLOCK, Envelope, PacketDecoder, has_packet_start_trim, ogg_encoder, probe, track_params,
};
use symphonia::core::formats::{FormatReader, TrackType};

mod workers;
use workers::{Halted, Pool, Reply, Stop, Work};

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

pub(crate) struct Processing<'a> {
    pub workers: NonZeroUsize,
    pub cancelled: &'a dyn Fn() -> bool,
    #[cfg(test)]
    pub fault: Option<Fault>,
}

impl<'a> Processing<'a> {
    pub fn new(cancelled: &'a dyn Fn() -> bool) -> Self {
        let workers = std::env::var("TABPAK_STEM_WORKERS")
            .ok()
            .and_then(|value| value.parse::<NonZeroUsize>().ok())
            .or_else(|| std::thread::available_parallelism().ok())
            .unwrap_or(NonZeroUsize::MIN);
        Self {
            workers: workers.min(NonZeroUsize::new(workers::MAX_WORKERS).unwrap()),
            cancelled,
            #[cfg(test)]
            fault: None,
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
    Encode,
    FullDisk,
}

#[cfg(test)]
type SinkWriter = fn(&mut File, &[u8]) -> io::Result<()>;

#[cfg(test)]
impl Fault {
    fn writer(self) -> Option<SinkWriter> {
        (self == Self::FullDisk).then_some(|_, _| {
            Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "injected disk is full",
            ))
        })
    }
}

#[derive(Clone)]
struct Source {
    index: usize,
    bytes: StemBytes,
    rate: u32,
    channels: usize,
    packet_trim: bool,
}

#[derive(Clone)]
struct StemBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for StemBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

fn open(bytes: &StemBytes) -> Result<Box<dyn FormatReader>, String> {
    probe(Box::new(Cursor::new(bytes.clone())), "opus")
}

impl Source {
    fn new(index: usize, bytes: Vec<u8>) -> Result<Self, String> {
        let bytes = StemBytes(Arc::new(bytes));
        let mut format = open(&bytes)?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or("no audio track")?
            .clone();
        let params = track_params(&track)?;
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
        let packet_trim = track
            .delay
            .filter(|&delay| delay > 0)
            .map(|_| has_packet_start_trim(&mut *format, &track))
            .transpose()?
            .unwrap_or(false);
        Ok(Self {
            index,
            bytes,
            rate,
            channels,
            packet_trim,
        })
    }

    fn decoder(self) -> Result<StemDecoder, ReadError> {
        let format = open(&self.bytes)?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or("no audio track")?
            .clone();
        let track_delay = track.delay.unwrap_or(0) as usize;
        let packets = PacketDecoder::new(format, &track)?;
        Ok(StemDecoder {
            packets,
            rate: self.rate,
            channels: self.channels,
            at: 0,
            track_delay,
            packet_trim: self.packet_trim,
            skip: if self.packet_trim { 0 } else { track_delay },
        })
    }
}

enum ReadError {
    Decode(String),
    Trim(bool),
    Cancelled,
}

impl From<String> for ReadError {
    fn from(error: String) -> Self {
        Self::Decode(error)
    }
}

impl From<&str> for ReadError {
    fn from(error: &str) -> Self {
        Self::Decode(error.into())
    }
}

enum Failure {
    Decode(usize, ReadError),
    Encode(String),
    Write(String),
    Worker(String),
    Cancelled,
}

impl Failure {
    fn write(error: io::Error) -> Self {
        Self::Write(error.to_string())
    }
}

impl From<Failure> for MixError {
    fn from(error: Failure) -> Self {
        match error {
            Failure::Decode(_, ReadError::Decode(error)) => Self::Decode(error),
            Failure::Decode(_, ReadError::Trim(_)) => {
                Self::Decode("audio delay changed while decoding".into())
            }
            Failure::Cancelled | Failure::Decode(_, ReadError::Cancelled) => Self::Cancelled,
            Failure::Encode(error) | Failure::Worker(error) => Self::Encode(error),
            Failure::Write(error) => Self::Write(error),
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
    Pending(Source),
    Open(StemDecoder),
}

impl Decoder {
    fn read_block(self, stop: &Stop) -> Result<(Option<Self>, Block), ReadError> {
        let mut decoder = match self {
            Self::Pending(source) => source.decoder()?,
            Self::Open(decoder) => decoder,
        };
        let mut block = Block::default();
        for channel in &mut block.channels[..decoder.channels.min(2)] {
            channel.reserve_exact(ENCODE_BLOCK);
        }
        let ended = decoder.read_block(&mut block, stop)?;
        Ok(((!ended).then_some(Self::Open(decoder)), block))
    }
}

struct StemDecoder {
    packets: PacketDecoder,
    rate: u32,
    channels: usize,
    at: usize,
    track_delay: usize,
    packet_trim: bool,
    skip: usize,
}

impl StemDecoder {
    fn read_block(&mut self, block: &mut Block, stop: &Stop) -> Result<bool, ReadError> {
        while block.frames() < ENCODE_BLOCK {
            if self.at == self.packets.samples().len() {
                if stop.stopped() {
                    return Err(ReadError::Cancelled);
                }
                let Some((rate, channels)) = self.packets.next(true)? else {
                    self.packets.check_audio()?;
                    if self.track_delay > 0 && self.packet_trim != self.packets.trimmed_start {
                        return Err(ReadError::Trim(self.packets.trimmed_start));
                    }
                    return Ok(true);
                };
                if (rate, channels) != (self.rate, self.channels) {
                    return Err("audio format changed while decoding".into());
                }
                let skipped = self.skip.min(self.packets.samples().len() / channels);
                self.skip -= skipped;
                self.at = skipped * channels;
            }
            let need = (ENCODE_BLOCK - block.frames()) * self.channels;
            let samples = self.packets.samples();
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

struct Pass {
    decoders: Vec<Option<Decoder>>,
}

impl Pass {
    fn new(sources: &[Source]) -> Self {
        Self {
            decoders: sources
                .iter()
                .cloned()
                .map(|source| Some(Decoder::Pending(source)))
                .collect(),
        }
    }

    fn read_round(
        &mut self,
        pool: &Pool<'_>,
        mut consume: impl FnMut(Vec<(usize, Block)>) -> Result<(), Halted>,
    ) -> Result<bool, Halted> {
        let mut has_frames = false;
        for (batch, decoders) in self.decoders.chunks_mut(pool.width()).enumerate() {
            let offset = batch * pool.width();
            let jobs = decoders
                .iter_mut()
                .enumerate()
                .filter_map(|(slot, decoder)| {
                    let lane = (batch + slot) % pool.width();
                    Some((lane, Work::Decode(offset + slot, decoder.take()?)))
                });
            let mut blocks = Vec::new();
            for reply in pool.batch(jobs)? {
                let Reply::Decoded(index, decoder, block) = reply else {
                    unreachable!()
                };
                decoders[index - offset] = decoder;
                if block.frames() > 0 {
                    has_frames = true;
                    blocks.push((index, block));
                }
            }
            consume(blocks)?;
        }
        Ok(has_frames)
    }
}

struct Analysis {
    envelopes: Vec<Option<Envelope>>,
    frames: u64,
    gain: f32,
}

fn analyze(
    pool: &Pool<'_>,
    sources: &[Source],
    picked: &[usize],
    rate: u32,
) -> Result<Analysis, Halted> {
    let mut envelopes: Vec<_> = sources
        .iter()
        .map(|s| picked.contains(&s.index).then(|| Envelope::new(rate)))
        .collect();
    let mut pass = Pass::new(sources);
    let (mut frames, mut peak) = (0, 0.0f32);
    loop {
        let mut full = Block::default();
        if !pass.read_round(pool, |blocks| {
            for (index, block) in blocks {
                let channels = sources[index].channels.min(2);
                full.add(&block, channels);
                if let Some(envelope) = &mut envelopes[index] {
                    envelope.push(&block.channels[..channels]);
                }
            }
            Ok(())
        })? {
            break;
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
    stop: &'a Stop,
    #[cfg(test)]
    write: Option<SinkWriter>,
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
        #[cfg(test)]
        let result = match self.write {
            Some(write) => write(&mut self.file, block),
            None => self.file.write_all(block),
        };
        #[cfg(not(test))]
        let result = self.file.write_all(block);
        result
            .inspect_err(|error| {
                self.stop.fail(Failure::Write(error.to_string()));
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

impl Stream {
    fn lane(self, pool: &Pool<'_>) -> usize {
        // Vorbis state stays on the thread that created it.
        self.id % pool.width()
    }
}

fn encode(
    pool: &Pool<'_>,
    sources: &[Source],
    rate: u32,
    analysis: Analysis,
) -> Result<StemMix, Halted> {
    let full = Stream { id: 0, channels: 2 };
    let backing = Stream { id: 1, channels: 2 };
    let has_backing = analysis.envelopes.iter().any(Option::is_none);
    let parts: Vec<_> = sources
        .iter()
        .zip(&analysis.envelopes)
        .scan(2, |id, (source, envelope)| {
            Some(envelope.as_ref().map(|_| {
                let stream = Stream {
                    id: *id,
                    channels: source.channels.min(2),
                };
                *id += 1;
                stream
            }))
        })
        .collect();
    let mut pass = Pass::new(sources);
    loop {
        let (mut full_block, mut backing_block) = (Block::default(), Block::default());
        if !pass.read_round(pool, |blocks| {
            let jobs = blocks.into_iter().filter_map(|(index, block)| {
                let channels = sources[index].channels.min(2);
                full_block.add(&block, channels);
                if parts[index].is_none() {
                    backing_block.add(&block, channels);
                }
                let stream = parts[index]?;
                Some((
                    stream.lane(pool),
                    Work::Encode(stream, block, analysis.gain),
                ))
            });
            pool.batch(jobs)?;
            Ok(())
        })? {
            break;
        }
        let mut mixes = [Some(full_block), has_backing.then_some(backing_block)];
        for (index, blocks) in mixes.chunks_mut(pool.width()).enumerate() {
            pool.batch(blocks.iter_mut().enumerate().filter_map(|(slot, block)| {
                let stream = [full, backing][index * pool.width() + slot];
                Some((
                    stream.lane(pool),
                    Work::Encode(stream, block.take()?, analysis.gain),
                ))
            }))?;
        }
    }

    let mut streams = vec![Some(full), has_backing.then_some(backing)];
    streams.extend(parts.iter().flatten().copied().map(Some));
    let mut files = BTreeMap::new();
    for batch in streams.chunks(pool.width()) {
        for reply in pool.batch(
            batch
                .iter()
                .flatten()
                .map(|&stream| (stream.lane(pool), Work::Finish(stream))),
        )? {
            let Reply::Finished(id, file) = reply else {
                unreachable!()
            };
            files.insert(id, file);
        }
    }
    let parts = sources
        .iter()
        .zip(parts)
        .zip(analysis.envelopes)
        .filter_map(|((source, part), envelope)| {
            let (stream, envelope) = part.zip(envelope)?;
            let (starts, last_sound) = envelope.onsets();
            Some((
                source.index,
                PartAudio {
                    starts,
                    last_sound,
                    ogg: files.remove(&stream.id).unwrap(),
                },
            ))
        })
        .collect();
    Ok(StemMix {
        parts,
        backing: files.remove(&backing.id),
        full: files.remove(&full.id).unwrap(),
        seconds: analysis.frames as f64 / f64::from(rate),
    })
}

pub(crate) fn mix(
    stems: Vec<(usize, Vec<u8>)>,
    is_listed: impl Fn(usize) -> bool,
    picked: &[usize],
    scratch: &Path,
    processing: &Processing<'_>,
) -> Result<StemMix, MixError> {
    let mut sources = Vec::new();
    for (index, bytes) in stems {
        match Source::new(index, bytes) {
            Ok(source) => sources.push(source),
            Err(error) if is_listed(index) => return Err(MixError::Decode(error)),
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
        let analysis = match workers::run(rate, scratch, processing, |pool| {
            analyze(pool, &sources, picked, rate)
        }) {
            Ok(analysis) => analysis,
            Err(Failure::Decode(i, ReadError::Trim(trim))) => {
                sources[i].packet_trim = trim;
                continue;
            }
            Err(Failure::Decode(i, ReadError::Decode(_))) if !is_listed(sources[i].index) => {
                // A failed unlisted stem may already have contributed to the peak.
                sources.remove(i);
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        return workers::run(rate, scratch, processing, |pool| {
            let mix = encode(pool, &sources, rate, analysis)?;
            pool.check_cancelled()?;
            Ok(mix)
        })
        .map_err(MixError::from);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Seek;

    #[test]
    fn encoded_stems_share_one_limit_including_final_writes() {
        let total = Mutex::new(ENCODED_LIMIT - 3);
        let stop = Stop::default();
        let sink = || Encoded {
            file: tempfile::tempfile().unwrap(),
            total: &total,
            stop: &stop,
            write: None,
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
