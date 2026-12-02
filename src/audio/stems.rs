use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Cursor, Write};
use std::rc::Rc;
use std::sync::Arc;

use super::{ENCODE_BLOCK, Envelope, PacketDecoder, has_packet_start_trim, ogg_encoder, probe, track_params};
use symphonia::core::formats::{FormatReader, TrackType};
use vorbis_rs::VorbisEncoder;

pub(crate) struct PartAudio {
    pub starts: Vec<f64>,
    pub last_sound: f64,
    pub ogg: Vec<u8>,
}

pub(crate) struct StemMix {
    pub parts: BTreeMap<usize, PartAudio>,
    pub backing: Option<Vec<u8>>,
    pub full: Vec<u8>,
    pub seconds: f64,
}

pub(crate) enum MixError {
    Decode(String),
    Rates(BTreeSet<u32>),
    Empty,
    Encode(String),
}

struct Source {
    index: usize,
    bytes: StemBytes,
    rate: u32,
    channels: usize,
    packet_trim: Option<bool>,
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
        let format = open(&bytes)?;
        let track = format.default_track(TrackType::Audio).ok_or("no audio track")?;
        let params = track_params(track)?;
        let rate = params.sample_rate.filter(|&rate| rate > 0).ok_or("no sample rate")?;
        let channels = params.channels.as_ref().map(|channels| channels.count()).filter(|&count| count > 0).ok_or("no audio channels")?;
        Ok(Self { index, bytes, rate, channels, packet_trim: None })
    }

    fn decoder(&mut self) -> Result<StemDecoder, String> {
        let mut format = open(&self.bytes)?;
        let track = format.default_track(TrackType::Audio).ok_or("no audio track")?.clone();
        let delay = track.delay.unwrap_or(0) as usize;
        if delay > 0 && self.packet_trim.is_none() {
            self.packet_trim = Some(has_packet_start_trim(&mut *format, &track)?);
            format = open(&self.bytes)?;
        }
        let packets = PacketDecoder::new(format, &track)?;
        Ok(StemDecoder {
            packets,
            rate: self.rate,
            channels: self.channels,
            block: (0..self.channels.min(2)).map(|_| Vec::with_capacity(ENCODE_BLOCK)).collect(),
            at: 0,
            ended: false,
            track_delay: delay,
            packet_trim: self.packet_trim.unwrap_or(false),
            skip: if self.packet_trim == Some(true) { 0 } else { delay },
        })
    }
}

enum ReadError {
    Decode(String),
    Trim(bool),
}

type StemError = (usize, ReadError);

struct StemDecoder {
    packets: PacketDecoder,
    rate: u32,
    channels: usize,
    block: Vec<Vec<f32>>,
    at: usize,
    ended: bool,
    track_delay: usize,
    packet_trim: bool,
    skip: usize,
}

impl StemDecoder {
    fn read_block(&mut self) -> Result<(), ReadError> {
        self.block.iter_mut().for_each(Vec::clear);
        while !self.ended && self.block[0].len() < ENCODE_BLOCK {
            if self.at == self.packets.samples().len() {
                let Some((rate, channels)) = self.packets.next(false).map_err(ReadError::Decode)? else {
                    self.packets.check_audio().map_err(ReadError::Decode)?;
                    if self.track_delay > 0 && self.packet_trim != self.packets.trimmed_start {
                        return Err(ReadError::Trim(self.packets.trimmed_start));
                    }
                    self.ended = true;
                    break;
                };
                if (rate, channels) != (self.rate, self.channels) {
                    return Err(ReadError::Decode("audio format changed while decoding".into()));
                }
                let skipped = self.skip.min(self.packets.samples().len() / channels);
                self.skip -= skipped;
                self.at = skipped * channels;
            }
            let need = (ENCODE_BLOCK - self.block[0].len()) * self.channels;
            let samples = self.packets.samples();
            let end = (self.at + need).min(samples.len());
            let block = &samples[self.at..end];
            if self.channels == 1 {
                self.block[0].extend_from_slice(block);
            } else {
                let [left, right] = self.block.as_mut_slice() else { unreachable!() };
                for frame in block.chunks_exact(self.channels) {
                    left.push(frame[0]);
                    right.push(frame[1]);
                }
            }
            self.at = end;
        }
        Ok(())
    }
}

fn open_pass(sources: &mut [Source]) -> Result<Vec<StemDecoder>, StemError> {
    sources.iter_mut().enumerate().map(|(i, source)| {
        source.decoder().map_err(|error| (i, ReadError::Decode(error)))
    }).collect()
}

fn read_pass(stems: &mut [StemDecoder]) -> Result<bool, StemError> {
    let mut has_frames = false;
    for (i, stem) in stems.iter_mut().enumerate() {
        stem.read_block().map_err(|error| (i, error))?;
        has_frames |= !stem.block[0].is_empty();
    }
    Ok(has_frames)
}

fn sum<'a>(mix: &mut [Vec<f32>; 2], stems: impl Iterator<Item = &'a StemDecoder>) {
    mix.iter_mut().for_each(Vec::clear);
    for stem in stems {
        for (c, out) in mix.iter_mut().enumerate() {
            let channel = &stem.block[c.min(stem.block.len() - 1)];
            if out.len() < channel.len() {
                out.resize(channel.len(), 0.0);
            }
            for (out, sample) in out.iter_mut().zip(channel) {
                *out += sample;
            }
        }
    }
}

struct Analysis {
    envelopes: Vec<Option<Envelope>>,
    frames: u64,
    gain: f32,
}

fn analyze(sources: &mut [Source], picked: &[usize], rate: u32) -> Result<Analysis, StemError> {
    let mut envelopes: Vec<_> = sources.iter().map(|s| picked.contains(&s.index).then(|| Envelope::new(rate))).collect();
    let mut stems = open_pass(sources)?;
    let mut full = [Vec::new(), Vec::new()];
    let (mut frames, mut peak) = (0, 0.0f32);
    while read_pass(&mut stems)? {
        sum(&mut full, stems.iter());
        frames += full[0].len() as u64;
        peak = full.iter().flatten().fold(peak, |m, x| m.max(x.abs()));
        for (envelope, stem) in envelopes.iter_mut().zip(&stems) {
            if let Some(envelope) = envelope {
                envelope.push(&stem.block);
            }
        }
    }
    Ok(Analysis { envelopes, frames, gain: if peak > 0.98 { 0.98 / peak } else { 1.0 } })
}

const ENCODED_LIMIT: usize = 128 * 1024 * 1024;

struct Encoded {
    bytes: Vec<u8>,
    total: Rc<Cell<usize>>,
}

impl Write for Encoded {
    fn write(&mut self, block: &[u8]) -> io::Result<usize> {
        let total = self.total.get() + block.len();
        if total > ENCODED_LIMIT {
            return Err(io::Error::other("encoded stems exceed the 128 MiB song limit"));
        }
        self.bytes.extend_from_slice(block);
        self.total.set(total);
        Ok(block.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_block(encoder: &mut VorbisEncoder<Encoded>, block: &mut [Vec<f32>], gain: f32) -> Result<(), MixError> {
    if !block[0].is_empty() {
        block.iter_mut().flatten().for_each(|sample| *sample *= gain);
        encoder.encode_audio_block(block).map_err(|e| MixError::Encode(e.to_string()))?;
    }
    Ok(())
}

fn finish(encoder: VorbisEncoder<Encoded>) -> Result<Vec<u8>, MixError> {
    encoder.finish().map(|out| out.bytes).map_err(|e| MixError::Encode(e.to_string()))
}

fn encode(sources: &mut [Source], rate: u32, analysis: Analysis) -> Result<StemMix, MixError> {
    let total = Rc::new(Cell::new(0));
    let encoder = |count| ogg_encoder(rate, count, Encoded { bytes: Vec::new(), total: Rc::clone(&total) }).map_err(MixError::Encode);
    let mut parts = analysis.envelopes.iter().zip(sources.iter())
        .map(|(envelope, source)| envelope.as_ref().map(|_| encoder(source.channels.min(2))).transpose())
        .collect::<Result<Vec<_>, _>>()?;
    let mut backing_encoder = parts.iter().any(Option::is_none).then(|| encoder(2)).transpose()?;
    let mut full_encoder = encoder(2)?;
    let mut stems = open_pass(sources).map_err(decode_error)?;
    let mut full = [Vec::new(), Vec::new()];
    let mut backing = [Vec::new(), Vec::new()];
    while read_pass(&mut stems).map_err(decode_error)? {
        sum(&mut full, stems.iter());
        encode_block(&mut full_encoder, &mut full, analysis.gain)?;
        if let Some(encoder) = &mut backing_encoder {
            sum(&mut backing, stems.iter().zip(&parts).filter_map(|(stem, part)| part.is_none().then_some(stem)));
            encode_block(encoder, &mut backing, analysis.gain)?;
        }
        for (stem, part) in stems.iter_mut().zip(&mut parts) {
            if let Some(encoder) = part {
                encode_block(encoder, &mut stem.block, analysis.gain)?;
            }
        }
    }
    let mut picked = BTreeMap::new();
    for ((source, part), envelope) in sources.iter().zip(parts).zip(analysis.envelopes) {
        if let Some((encoder, envelope)) = part.zip(envelope) {
            let (starts, last_sound) = envelope.onsets();
            picked.insert(source.index, PartAudio { starts, last_sound, ogg: finish(encoder)? });
        }
    }
    Ok(StemMix {
        parts: picked,
        backing: backing_encoder.map(finish).transpose()?,
        full: finish(full_encoder)?,
        seconds: analysis.frames as f64 / f64::from(rate),
    })
}

fn decode_error((_, error): StemError) -> MixError {
    MixError::Decode(match error {
        ReadError::Decode(error) => error,
        ReadError::Trim(_) => "audio delay changed while decoding".into(),
    })
}

pub(crate) fn mix(
    stems: Vec<(usize, Vec<u8>)>,
    is_listed: impl Fn(usize) -> bool,
    picked: &[usize],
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
        match analyze(&mut sources, picked, rate) {
            Ok(analysis) => return encode(&mut sources, rate, analysis),
            Err((i, ReadError::Trim(trim))) => sources[i].packet_trim = Some(trim),
            Err((i, ReadError::Decode(error))) if is_listed(sources[i].index) => return Err(MixError::Decode(error)),
            Err((i, ReadError::Decode(_))) => {
                // Discard any peak and envelope data that included the failed stem.
                sources.remove(i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_stems_share_one_limit_including_final_writes() {
        let total = Rc::new(Cell::new(ENCODED_LIMIT - 3));
        let sink = || Encoded { bytes: Vec::new(), total: Rc::clone(&total) };
        let mut first = sink();
        let mut second = sink();
        first.write_all(&[0, 0]).unwrap();
        assert!(second.write_all(&[0, 0]).is_err());
        assert!(second.bytes.is_empty());
        second.write_all(&[0]).unwrap();
        assert!(first.write_all(&[0]).is_err());
    }
}
