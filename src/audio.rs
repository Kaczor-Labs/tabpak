//! The song's audio: a recording fetched from YouTube by yt-dlp, Songsterr's own sound, or the player's file;
//! packed as Ogg Vorbis (the format every feedpak reader plays).

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::num::{NonZeroU8, NonZeroU32};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use symphonia::core::codecs::audio::{
    AudioCodecParameters, AudioDecoder, AudioDecoderOptions, well_known::CODEC_ID_VORBIS,
};
use symphonia::core::errors::Error;
use symphonia::core::formats::{
    FormatOptions, FormatReader, Track, TrackType, probe::Hint, well_known::FORMAT_ID_OGG,
};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

use crate::songsterr::http_get;

pub(crate) mod stems;

/// Decoded audio, one buffer per channel.
pub struct Pcm {
    pub rate: u32,
    pub channels: Vec<Vec<f32>>,
}

impl Pcm {
    pub fn seconds(&self) -> f64 {
        self.channels
            .first()
            .map(|c| c.len() as f64 / self.rate as f64)
            .unwrap_or(0.0)
    }
}

/// Folders a Mac app started from Finder doesn't have on its PATH.
const EXTRA_DIRS: [&str; 4] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(Path::new(&home).join(".local/bin"));
    }
    dirs.extend(EXTRA_DIRS.iter().map(PathBuf::from));
    dirs
}

pub fn find_tool(name: &str) -> Option<PathBuf> {
    search_dirs()
        .into_iter()
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn tool(name: &str) -> Result<Command, String> {
    let path = find_tool(name)
        .ok_or_else(|| format!("{name} isn't installed. In Terminal: brew install {name}"))?;
    let mut cmd = Command::new(path);
    if let Ok(joined) = std::env::join_paths(search_dirs()) {
        cmd.env("PATH", joined); // yt-dlp looks for its own helpers there
    }
    Ok(cmd)
}

fn last_line(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("it failed without a message");
    let line = line.trim().trim_start_matches("ERROR: ");
    line.split(". ").next().unwrap_or(line).to_string()
}

/// A YouTube video ID is 11 letters, digits, `_` or `-`; anything else must not reach yt-dlp or a URL.
pub fn validate_video_id(id: &str) -> Result<&str, &'static str> {
    if id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Ok(id)
    } else {
        Err("That isn't a YouTube video ID. Use the 11 characters after v= in the video's link.")
    }
}

/// Download a YouTube video's audio into `dir`; `progress` gets 0 to 1.
pub fn download(
    video_id: &str,
    dir: &Path,
    progress: &mut dyn FnMut(f32),
) -> Result<PathBuf, String> {
    validate_video_id(video_id)?;
    let mut child = tool("yt-dlp")?
        .args([
            "--no-warnings",
            "--no-playlist",
            "-q",
            "--progress",
            "--newline",
        ])
        .args(["-f", "bestaudio[ext=m4a]/bestaudio", "-o"])
        .arg(dir.join(format!("{video_id}.%(ext)s")))
        .arg(format!("https://www.youtube.com/watch?v={video_id}"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("yt-dlp didn't start: {e}"))?;
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(percent) = line
                .split('%')
                .next()
                .and_then(|s| s.split_whitespace().last())
                .and_then(|s| s.parse::<f32>().ok())
            {
                progress((percent / 100.0).clamp(0.0, 1.0));
            }
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(last_line(&out.stderr));
    }
    std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.file_stem().is_some_and(|s| s == video_id))
        .ok_or_else(|| "yt-dlp finished without a file".to_string())
}

/// The built-in decoders plus Opus, which Songsterr's own sound comes in.
fn codecs() -> &'static symphonia::core::codecs::registry::CodecRegistry {
    static CODECS: OnceLock<symphonia::core::codecs::registry::CodecRegistry> = OnceLock::new();
    CODECS.get_or_init(|| {
        let mut registry = symphonia::core::codecs::registry::CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut registry);
        registry.register_audio_decoder_at_tier::<symphonia_opus::OpusDecoder>(
            symphonia::core::common::Tier::Fallback,
        );
        registry
    })
}

fn probe(source: Box<dyn MediaSource>, ext: &str) -> Result<Box<dyn FormatReader>, String> {
    let mss = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    if !ext.is_empty() {
        hint.with_extension(ext);
    }
    symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| e.to_string())
}

fn track_params(track: &Track) -> Result<&AudioCodecParameters, String> {
    match &track.codec_params {
        Some(symphonia::core::codecs::CodecParameters::Audio(params)) => Ok(params),
        _ => Err("no audio codec parameters".into()),
    }
}

struct PacketDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    chunk: Vec<f32>,
    range: Range<usize>,
    trimmed_start: bool,
    has_samples: bool,
}

impl PacketDecoder {
    fn new(format: Box<dyn FormatReader>, track: &Track) -> Result<Self, String> {
        let decoder = codecs()
            .make_audio_decoder(track_params(track)?, &AudioDecoderOptions::default())
            .map_err(|e| e.to_string())?;
        Ok(Self {
            format,
            decoder,
            track_id: track.id,
            chunk: Vec::new(),
            range: 0..0,
            trimmed_start: false,
            has_samples: false,
        })
    }

    fn samples(&self) -> &[f32] {
        &self.chunk[self.range.clone()]
    }

    fn check_audio(&self) -> Result<(), String> {
        self.has_samples
            .then_some(())
            .ok_or_else(|| "no audio decoded".into())
    }

    fn next(&mut self, strict: bool) -> Result<Option<(u32, usize)>, String> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(None),
                Err(Error::ResetRequired) if !strict => return Ok(None),
                Err(_) if !strict && self.has_samples => return Ok(None),
                Err(e) => return Err(e.to_string()),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let buf = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                Err(Error::DecodeError(_)) if !strict => continue,
                Err(e) => return Err(e.to_string()),
            };
            let rate = buf.spec().rate();
            let count = buf.spec().channels().count();
            self.chunk.clear();
            buf.copy_to_vec_interleaved(&mut self.chunk);
            // The encoder's lead-in and padding are not part of the song.
            let frames = self.chunk.len() / count.max(1);
            let lead = (packet.trim_start.get() as usize).min(frames);
            self.trimmed_start |= lead > 0;
            let tail = (packet.trim_end.get() as usize).min(frames - lead);
            self.range = lead * count..(frames - tail) * count;
            self.has_samples |= !self.range.is_empty();
            return Ok(Some((rate, count)));
        }
    }
}

fn decode_packets(
    format: Box<dyn FormatReader>,
    track: &Track,
    strict: bool,
    mut consume: impl FnMut(u32, usize, &[f32]) -> Result<(), String>,
) -> Result<(u32, usize, bool), String> {
    let mut packets = PacketDecoder::new(format, track)?;
    let (mut rate, mut count) = (0, 0);
    while let Some((r, c)) = packets.next(strict)? {
        (rate, count) = (r, c);
        consume(rate, count, packets.samples())?;
    }
    if rate == 0 || count == 0 {
        return Err("no audio decoded".into());
    }
    packets.check_audio()?;
    Ok((rate, count, packets.trimmed_start))
}

fn decode_symphonia(source: Box<dyn MediaSource>, ext: &str) -> Result<Pcm, String> {
    let format = probe(source, ext)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?
        .clone();
    let mut samples = Vec::new();
    let (rate, count, trimmed_start) = decode_packets(format, &track, false, |_, _, chunk| {
        samples.extend_from_slice(chunk);
        Ok(())
    })?;
    // Ogg names the lead-in on the track instead of on its first packets: 6.5 ms in Songsterr's Opus
    let lead = if trimmed_start {
        0
    } else {
        track.delay.unwrap_or(0) as usize
    };
    let frames = (samples.len() / count).saturating_sub(lead);
    let mut channels = vec![Vec::with_capacity(frames); count.min(2)];
    for frame in samples.chunks_exact(count).skip(lead) {
        for (c, buf) in channels.iter_mut().enumerate() {
            buf.push(frame[c]);
        }
    }
    Ok(Pcm { rate, channels })
}

fn decode_file(path: &Path) -> Result<Pcm, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    decode_symphonia(Box::new(file), extension(path))
}

fn extension(path: &Path) -> &str {
    path.extension().and_then(|e| e.to_str()).unwrap_or("")
}

fn probe_file(path: &Path) -> Result<Box<dyn FormatReader>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    probe(Box::new(file), extension(path))
}

fn has_packet_start_trim(format: &mut dyn FormatReader, track: &Track) -> Result<bool, String> {
    // The gapless Vorbis decoder emits no PCM for its priming packet.
    let mut priming = track_params(track)?.codec == CODEC_ID_VORBIS;
    while let Ok(Some(packet)) = format.next_packet() {
        if packet.track_id == track.id
            && !std::mem::take(&mut priming)
            && packet.trim_start.get() > 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn stream_pcm(
    path: &Path,
    force_track_delay: bool,
    strict: bool,
    mut consume: impl FnMut(u32, usize, &[f32]) -> Result<(), String>,
) -> Result<bool, String> {
    let mut format = probe_file(path)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?
        .clone();
    let delay = track.delay.unwrap_or(0) as usize;
    let packet_trim = if delay > 0 && !force_track_delay {
        let found = has_packet_start_trim(&mut *format, &track)?;
        format = probe_file(path)?;
        found
    } else {
        false
    };
    let mut remaining = if packet_trim { 0 } else { delay };
    let (_, _, trimmed_start) = decode_packets(format, &track, strict, |rate, count, samples| {
        if samples.is_empty() {
            return Ok(());
        }
        let skip = remaining.min(samples.len() / count);
        remaining -= skip;
        consume(rate, count, &samples[skip * count..])
    })?;
    Ok(delay == 0 || packet_trim == trimmed_start)
}

/// Decode audio held in memory; `ext` is the file ending it would have ("opus").
pub fn decode_bytes(data: Vec<u8>, ext: &str) -> Result<Pcm, String> {
    decode_symphonia(Box::new(std::io::Cursor::new(data)), ext)
}

/// Several recordings of the same length and rate played at once: Songsterr's instrument stems back into a mix.
pub fn mix(parts: &[&Pcm]) -> Option<Pcm> {
    let first = parts.first()?;
    let frames = parts.iter().map(|p| p.channels[0].len()).max()?;
    let mut channels = vec![vec![0.0f32; frames]; 2];
    for part in parts.iter().filter(|p| p.rate == first.rate) {
        for (c, out) in channels.iter_mut().enumerate() {
            let source = &part.channels[c.min(part.channels.len() - 1)];
            for (o, x) in out.iter_mut().zip(source) {
                *o += x;
            }
        }
    }
    Some(Pcm {
        rate: first.rate,
        channels,
    })
}

impl Pcm {
    /// The loudest sample, 0 to 1 and beyond when it would clip.
    pub fn peak(&self) -> f32 {
        self.channels
            .iter()
            .flatten()
            .fold(0.0f32, |m, x| m.max(x.abs()))
    }

    pub fn scale(&mut self, gain: f32) {
        self.channels.iter_mut().flatten().for_each(|x| *x *= gain);
    }
}

/// Where a sound begins after at least 0.4 s of silence, and where the last sound ends, in seconds. Loudness is
/// read in windows of a millisecond against the loudest one: under 0.2% is silence, and a start counts when
/// the sound passes 2% within 30 ms. The start of the audio counts as after silence.
pub fn sound_starts(pcm: &Pcm) -> (Vec<f64>, f64) {
    let mut envelope = Envelope::new(pcm.rate);
    envelope.push(&pcm.channels);
    envelope.onsets()
}

struct Envelope {
    rate: u32,
    hop: usize,
    pending: usize,
    squares: f32,
    level: Vec<f32>,
}

impl Envelope {
    fn new(rate: u32) -> Self {
        Self {
            rate,
            hop: (rate / 1000).max(1) as usize,
            pending: 0,
            squares: 0.0,
            level: Vec::new(),
        }
    }

    fn push(&mut self, channels: &[Vec<f32>]) {
        let frames = channels.iter().map(Vec::len).min().unwrap_or(0);
        for i in 0..frames {
            let summed = channels.iter().map(|c| c[i]).sum::<f32>();
            self.squares += summed.powi(2);
            self.pending += 1;
            if self.pending == self.hop {
                self.level.push((self.squares / self.hop as f32).sqrt());
                (self.pending, self.squares) = (0, 0.0);
            }
        }
    }

    fn onsets(self) -> (Vec<f64>, f64) {
        let Self {
            rate, hop, level, ..
        } = self;
        onset_times(rate, hop, &level)
    }
}

fn onset_times(rate: u32, hop: usize, level: &[f32]) -> (Vec<f64>, f64) {
    let peak = level.iter().copied().fold(0.0, f32::max);
    let at = |w: usize| (w * hop) as f64 / rate as f64;
    let (mut starts, mut last, mut silent) = (Vec::new(), 0.0, 400);
    for (w, &now) in level.iter().enumerate() {
        if now < peak * 0.002 || peak == 0.0 {
            silent += 1;
            continue;
        }
        if silent >= 400
            && level[w..(w + 30).min(level.len())]
                .iter()
                .any(|l| *l > peak * 0.02)
        {
            starts.push(at(w));
        }
        (silent, last) = (0, at(w + 1));
    }
    (starts, last)
}

/// Decode an audio file. What the built-in decoders can't read (Opus, for one) goes through ffmpeg when it's
/// installed.
pub fn decode(path: &Path) -> Result<Pcm, String> {
    let first = match decode_file(path) {
        Ok(pcm) => return Ok(pcm),
        Err(e) => e,
    };
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let wav = fallback_wav(path, scratch.path(), &first)?;
    decode_file(wav.path())
}

fn fallback_wav(
    path: &Path,
    scratch: &Path,
    first: &str,
) -> Result<tempfile::NamedTempFile, String> {
    let Ok(mut ffmpeg) = tool("ffmpeg") else {
        return Err(format!("couldn't read the audio ({first})"));
    };
    let wav = tempfile::Builder::new()
        .suffix(".wav")
        .tempfile_in(scratch)
        .map_err(|e| e.to_string())?;
    let out = ffmpeg
        .args(["-v", "error", "-y", "-i"])
        .arg(path)
        .args(["-vn", "-c:a", "pcm_s16le"])
        .arg(wav.path())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "couldn't read the audio ({})",
            last_line(&out.stderr)
        ));
    }
    Ok(wav)
}

const ENCODE_BLOCK: usize = 1 << 16;

fn ogg_encoder<W: Write>(
    rate: u32,
    count: usize,
    out: W,
) -> Result<vorbis_rs::VorbisEncoder<W>, String> {
    let rate = NonZeroU32::new(rate).ok_or("no sample rate")?;
    let count = u8::try_from(count)
        .ok()
        .and_then(NonZeroU8::new)
        .ok_or("invalid channel count")?;
    vorbis_rs::VorbisEncoderBuilder::new(rate, count, out)
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())
}

/// Ogg Vorbis at the encoder's default quality (about 160 kbit/s for stereo).
pub fn encode_ogg(pcm: &Pcm) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder = ogg_encoder(pcm.rate, pcm.channels.len(), &mut out)?;
    let frames = pcm.channels[0].len();
    let mut at = 0;
    while at < frames {
        let end = (at + ENCODE_BLOCK).min(frames);
        let slices: Vec<&[f32]> = pcm.channels.iter().map(|c| &c[at..end]).collect();
        encoder
            .encode_audio_block(&slices)
            .map_err(|e| e.to_string())?;
        at = end;
    }
    encoder.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

struct OggBlocks {
    encoder: vorbis_rs::VorbisEncoder<File>,
    channels: Vec<Vec<f32>>,
    rate: u32,
    source_channels: usize,
    frames: u64,
}

impl OggBlocks {
    fn new(rate: u32, source_channels: usize, out: File) -> Result<Self, String> {
        let count = source_channels.min(2);
        Ok(Self {
            encoder: ogg_encoder(rate, count, out)?,
            channels: (0..count)
                .map(|_| Vec::with_capacity(ENCODE_BLOCK))
                .collect(),
            rate,
            source_channels,
            frames: 0,
        })
    }

    fn push(&mut self, rate: u32, count: usize, samples: &[f32]) -> Result<(), String> {
        if rate != self.rate || count != self.source_channels {
            return Err("audio format changed while decoding".into());
        }
        let mut frames = samples.chunks_exact(count);
        self.frames += frames.len() as u64;
        while frames.len() > 0 {
            let take = ENCODE_BLOCK - self.channels[0].len();
            for frame in frames.by_ref().take(take) {
                for (channel, &sample) in self.channels.iter_mut().zip(frame) {
                    channel.push(sample);
                }
            }
            if self.channels[0].len() == ENCODE_BLOCK {
                self.flush_block()?;
            }
        }
        Ok(())
    }

    fn flush_block(&mut self) -> Result<(), String> {
        let block: Vec<&[f32]> = self.channels.iter().map(Vec::as_slice).collect();
        self.encoder
            .encode_audio_block(&block)
            .map_err(|e| e.to_string())?;
        self.channels.iter_mut().for_each(Vec::clear);
        Ok(())
    }

    fn finish(mut self) -> Result<f64, String> {
        if !self.channels[0].is_empty() {
            self.flush_block()?;
        }
        self.encoder.finish().map_err(|e| e.to_string())?;
        Ok(self.frames as f64 / f64::from(self.rate))
    }
}

fn transcode_file(
    path: &Path,
    dest: &Path,
    force_track_delay: bool,
) -> Result<Option<f64>, String> {
    let mut out = Some(File::create(dest).map_err(|e| e.to_string())?);
    let mut blocks = None;
    let matched = stream_pcm(path, force_track_delay, false, |rate, count, samples| {
        if samples.is_empty() {
            return Ok(());
        }
        let encoder = match &mut blocks {
            Some(encoder) => encoder,
            None => blocks.insert(OggBlocks::new(
                rate,
                count,
                out.take().expect("encoder output"),
            )?),
        };
        encoder.push(rate, count, samples)
    })?;
    if !matched {
        return Ok(None);
    }
    blocks.ok_or("no audio decoded")?.finish().map(Some)
}

fn transcode(path: &Path, dest: &Path) -> Result<f64, String> {
    if let Some(seconds) = transcode_file(path, dest, false)? {
        return Ok(seconds);
    }
    // A damaged packet can declare a trim without producing samples.
    transcode_file(path, dest, true)?.ok_or_else(|| "audio delay changed while decoding".into())
}

#[derive(Default)]
struct Impulses {
    frames: u64,
    first: Option<u64>,
    last: Option<u64>,
    peak: f32,
}

impl Impulses {
    fn push(&mut self, channels: usize, samples: &[f32]) {
        for frame in samples.chunks_exact(channels) {
            let index = self.frames;
            self.frames += 1;
            let peak = frame.iter().map(|sample| sample.abs()).fold(0.0, f32::max);
            if peak < 0.1 {
                continue;
            }
            if self.last.is_none_or(|last| index - last > 4096) {
                self.first = self.first.or(self.last);
                self.last = Some(index);
                self.peak = peak;
            } else if peak > self.peak {
                self.last = Some(index);
                self.peak = peak;
            }
        }
    }

    fn positions(&self) -> (u64, Option<u64>, Option<u64>) {
        (self.frames, self.first.or(self.last), self.last)
    }
}

fn vorbis_track(path: &Path) -> Option<Track> {
    let format = probe_file(path).ok()?;
    let [track] = format.tracks() else {
        return None;
    };
    let params = track_params(track).ok()?;
    let channels = params.channels.as_ref()?.count();
    (format.format_info().format == FORMAT_ID_OGG
        && params.codec == CODEC_ID_VORBIS
        && (1..=2).contains(&channels))
    .then(|| track.clone())
}

fn verified_vorbis_duration(path: &Path, serial: u32) -> Option<f64> {
    use lewton::{inside_ogg::OggStreamReader, samples::InterleavedSamples};

    let mut packets = ogg::reading::PacketReader::new(BufReader::new(File::open(path).ok()?));
    let (mut started, mut ended) = (false, false);
    while let Some(packet) = packets.read_packet().ok()? {
        let first = !started;
        if packet.stream_serial() != serial || ended || packet.first_in_stream() != first {
            return None;
        }
        started = true;
        ended = packet.last_in_stream();
    }
    if !ended {
        return None;
    }
    let mut player = OggStreamReader::new(BufReader::new(File::open(path).ok()?)).ok()?;
    let rate = player.ident_hdr.audio_sample_rate;
    let count = usize::from(player.ident_hdr.audio_channels);
    let mut native = Impulses::default();
    while let Some(block) = player
        .read_dec_packet_generic::<InterleavedSamples<f32>>()
        .ok()?
    {
        native.push(count, &block.samples);
    }
    let mut tabpak = Impulses::default();
    let matched = stream_pcm(path, false, true, |decoded_rate, decoded_count, samples| {
        if (rate, count) != (decoded_rate, decoded_count) {
            return Err("Vorbis decoder format mismatch".into());
        }
        tabpak.push(count, samples);
        Ok(())
    })
    .ok()?;
    (matched && native.frames > 0 && native.positions() == tabpak.positions())
        .then(|| native.frames as f64 / f64::from(rate))
}

pub(crate) struct PackAudio {
    pub file: tempfile::NamedTempFile,
    pub seconds: f64,
}

pub(crate) fn prepare_for_pack(path: &Path, scratch: &Path) -> Result<PackAudio, String> {
    let mut file = tempfile::Builder::new()
        .suffix(".ogg")
        .tempfile_in(scratch)
        .map_err(|e| e.to_string())?;
    let ext = extension(path);
    if (ext.eq_ignore_ascii_case("ogg") || ext.eq_ignore_ascii_case("oga"))
        && vorbis_track(path).is_some()
    {
        io::copy(&mut File::open(path).map_err(|e| e.to_string())?, &mut file)
            .map_err(|e| e.to_string())?;
        if let Some(seconds) = vorbis_track(file.path())
            .and_then(|track| verified_vorbis_duration(file.path(), track.id))
        {
            return Ok(PackAudio { file, seconds });
        }
    }
    let seconds = match transcode(path, file.path()) {
        Ok(seconds) => seconds,
        Err(first) => {
            let wav = fallback_wav(path, scratch, &first)?;
            transcode(wav.path(), file.path())?
        }
    };
    Ok(PackAudio { file, seconds })
}

/// The video's thumbnail cut to a square JPEG; a song without a cover is fine.
pub fn cover(video_id: &str) -> Option<Vec<u8>> {
    cover_with(video_id, &http_get)
}

pub(crate) fn cover_with(
    video_id: &str,
    get: &impl Fn(&str) -> Result<Vec<u8>, String>,
) -> Option<Vec<u8>> {
    validate_video_id(video_id).ok()?;
    let raw = get(&format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")).ok()?;
    square_jpeg(&raw, 600)
}

pub fn square_jpeg(raw: &[u8], side: u32) -> Option<Vec<u8>> {
    let img = image::load_from_memory(raw).ok()?;
    let edge = img.width().min(img.height());
    let cut = img.crop_imm(
        (img.width() - edge) / 2,
        (img.height() - edge) / 2,
        edge,
        edge,
    );
    let sized = cut
        .resize_exact(side, side, image::imageops::FilterType::Lanczos3)
        .to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88)
        .encode_image(&sized)
        .ok()?;
    Some(out)
}

/// Read a whole file that must fit in memory (a cover picture, a downloaded tab).
pub fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    File::open(path)
        .and_then(|mut f| f.read_to_end(&mut data))
        .map_err(|e| e.to_string())?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_id_is_eleven_url_safe_ascii_characters() {
        for id in ["abcXYZ01234", "-_-_-_-_-_-", "a1B2c3D4e5F"] {
            assert_eq!(validate_video_id(id), Ok(id));
        }
        for id in [
            "",
            "abcXYZ0123",
            "abcXYZ012345",
            "abc/XYZ0123",
            "../../../..",
            "..abcXYZ012",
            "%(ext)s0123",
            "abc%2FXYZ01",
            "abc&XYZ0123",
            "abc?XYZ0123",
            "abc XYZ0123",
            "abcXYZ0123\n",
            "\tabcXYZ0123",
            "ąbcXYZ0123",
            "ąbcXYZ01234",
        ] {
            assert!(validate_video_id(id).is_err(), "{id:?}");
        }
    }

    #[test]
    fn a_bad_video_id_reaches_neither_yt_dlp_nor_a_url() {
        let get = |url: &str| -> Result<Vec<u8>, String> { panic!("unexpected request: {url}") };
        assert!(cover_with("../../../..", &get).is_none());
        assert!(
            download("%(ext)s0123", Path::new("."), &mut |_| {})
                .unwrap_err()
                .contains("YouTube video ID")
        );
    }

    #[test]
    fn onset_uses_final_peak_and_exact_gap_and_lookahead_windows() {
        let rate = 8777;
        let hop = 8;
        let edge = ENCODE_BLOCK / hop;
        let mut mono = vec![0.0; (edge + 861) * hop + 7];
        for (window, level) in [
            (0, 0.01),
            (1, 0.015),
            (2, 0.001),
            (401, 0.5),
            (802, 0.5),
            (edge - 29, 0.01),
            (edge, 0.5),
            (edge + 401, 0.01),
            (edge + 430 - 1, 1.0),
            (edge + 830, 0.01),
            (edge + 860, 0.5),
        ] {
            mono[window * hop..(window + 1) * hop].fill(level);
        }
        mono[(edge + 861) * hop..].fill(200.0);
        let at = |window: usize| (window * hop) as f64 / f64::from(rate);
        let expected = (vec![at(802), at(edge - 29), at(edge + 401)], at(edge + 861));
        let pcm = Pcm {
            rate,
            channels: vec![mono],
        };
        assert_eq!(sound_starts(&pcm), expected);
        let mut envelope = Envelope::new(rate);
        for block in pcm.channels[0].chunks(ENCODE_BLOCK - 3) {
            envelope.push(&[block.to_vec()]);
        }
        assert_eq!(envelope.onsets(), expected);
    }

    #[test]
    fn opposite_phase_stereo_has_no_onsets() {
        let pcm = Pcm {
            rate: 8000,
            channels: vec![vec![0.8; 8000], vec![-0.8; 8000]],
        };
        assert_eq!(sound_starts(&pcm), (vec![], 0.0));
    }

    #[test]
    fn sound_starts_are_found_after_silence() {
        // half a second of silence, a tone, a short gap the ear would not call silence, a tone, silence, a tone
        let rate = 8000;
        let mut mono = vec![0.0f32; 12000];
        let tone = |mono: &mut Vec<f32>, from: usize, to: usize| {
            (from..to).for_each(|i| mono[i] = if i % 8 < 4 { 0.5 } else { -0.5 })
        };
        tone(&mut mono, 4000, 4800);
        tone(&mut mono, 5600, 6400);
        tone(&mut mono, 10400, 11200);
        let (starts, last) = sound_starts(&Pcm {
            rate,
            channels: vec![mono.clone(), mono],
        });
        assert_eq!((starts, last), (vec![0.5, 1.3], 1.4));
    }

    #[test]
    fn a_square_cover_from_a_wide_thumbnail() {
        let wide = image::RgbImage::from_pixel(48, 36, image::Rgb([200, 40, 40]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(wide)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let jpeg = square_jpeg(&png, 32).unwrap();
        let back = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((back.width(), back.height()), (32, 32));
    }
}
