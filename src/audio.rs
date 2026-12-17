//! The song's audio: a recording fetched from YouTube by yt-dlp, Songsterr's own sound, or the player's file;
//! packed as Ogg Vorbis (the format every feedpak reader plays).

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::num::{NonZeroU8, NonZeroU32};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

use symphonia::core::codecs::audio::{
    AudioCodecParameters, AudioDecoder, AudioDecoderOptions, well_known::CODEC_ID_VORBIS,
};
use symphonia::core::formats::{
    FormatOptions, FormatReader, Track, TrackType, probe::Hint, well_known::FORMAT_ID_OGG,
};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

use crate::domain::VideoId;
use crate::host;

mod edit;
mod pool;
pub(crate) mod stems;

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

/// Why a video's audio didn't download.
pub(crate) enum DownloadError {
    /// A helper program isn't installed, so no other video downloads either.
    ToolMissing(crate::error::Error),
    Failed(String),
}

/// Download a YouTube video's audio into `dir`; `progress` gets 0 to 1.
pub(crate) fn download(
    video: &VideoId,
    dir: &Path,
    progress: &mut dyn FnMut(f32),
) -> Result<PathBuf, DownloadError> {
    let failed = DownloadError::Failed;
    let mut child = host::tool("yt-dlp")
        .map_err(DownloadError::ToolMissing)?
        .args([
            "--no-warnings",
            "--no-playlist",
            "-q",
            "--progress",
            "--newline",
        ])
        .args(["-f", "bestaudio[ext=m4a]/bestaudio", "-o"])
        .arg(dir.join(format!("{video}.%(ext)s")))
        .arg(format!("https://www.youtube.com/watch?v={video}"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| failed(format!("yt-dlp didn't start: {e}")))?;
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
    let out = child
        .wait_with_output()
        .map_err(|e| failed(e.to_string()))?;
    if !out.status.success() {
        return Err(failed(last_line(&out.stderr)));
    }
    std::fs::read_dir(dir)
        .map_err(|e| failed(e.to_string()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.file_stem().is_some_and(|s| s == video.as_str()))
        .ok_or_else(|| failed("yt-dlp finished without a file".to_string()))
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

/// One audio track decoded packet by packet, without what the encoder added: its lead-in and padding. Every read
/// or decode error is an error.
struct PcmStream {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track: Track,
    /// The rate and channel count of the first packet, which every packet keeps.
    spec: Option<(u32, usize)>,
    chunk: Vec<f32>,
    range: Range<usize>,
    /// What an MP4 file's edit list plays of its track.
    edit: Option<edit::Edit>,
    /// Lead-in frames still to cut, decided at the first frames: the track's delay, else the edit's lead-in, unless
    /// a packet has cut its own.
    skip: Option<usize>,
    /// Frames still to give when the edit list ends the track early, decided with `skip`.
    left: Option<usize>,
    trimmed: bool,
    has_samples: bool,
}

impl PcmStream {
    fn open(mut source: Box<dyn MediaSource>, ext: &str) -> Result<Self, String> {
        let edit = if source.is_seekable() {
            edit::sound_edit(&mut source)
        } else {
            None
        };
        let format = probe(source, ext)?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or("no audio track")?
            .clone();
        let decoder = codecs()
            .make_audio_decoder(track_params(&track)?, &AudioDecoderOptions::default())
            .map_err(|e| e.to_string())?;
        Ok(Self {
            format,
            decoder,
            track,
            spec: None,
            chunk: Vec::new(),
            range: 0..0,
            edit,
            skip: None,
            left: None,
            trimmed: false,
            has_samples: false,
        })
    }

    fn open_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        Self::open(Box::new(file), extension(path))
    }

    /// The rate and channel count of the frames.
    fn spec(&self) -> (u32, usize) {
        self.spec.unwrap_or_default()
    }

    /// The frames the last `advance` decoded, interleaved.
    fn frames(&self) -> &[f32] {
        &self.chunk[self.range.clone()]
    }

    /// Decode up to the next frames; false at the end of the track.
    fn advance(&mut self) -> Result<bool, String> {
        loop {
            if self.left == Some(0) {
                return Ok(false);
            }
            let Some(packet) = self.format.next_packet().map_err(|e| e.to_string())? else {
                return if self.has_samples {
                    Ok(false)
                } else {
                    Err("no audio decoded".into())
                };
            };
            if packet.track_id != self.track.id {
                continue;
            }
            let buf = self.decoder.decode(&packet).map_err(|e| e.to_string())?;
            let spec = (buf.spec().rate(), buf.spec().channels().count());
            if *self.spec.get_or_insert(spec) != spec {
                return Err("audio format changed while decoding".into());
            }
            let count = spec.1.max(1);
            self.chunk.clear();
            buf.copy_to_vec_interleaved(&mut self.chunk);
            let frames = self.chunk.len() / count;
            let lead = (packet.trim_start.get() as usize).min(frames);
            let tail = (packet.trim_end.get() as usize).min(frames - lead);
            self.trimmed |= lead > 0;
            if lead + tail == frames {
                continue;
            }
            self.has_samples = true;
            if self.skip.is_none() {
                // Ogg can name the lead-in on the track instead of on its first packets: 6.5 ms in Songsterr's
                // Opus. An MP4 file names it in its edit list, with the frames it plays after it.
                let edit = self.edit.as_ref().filter(|_| self.track.delay.is_none());
                let delay = match (self.track.delay, edit) {
                    (Some(delay), _) => delay as usize,
                    (None, Some(edit)) => edit.skip(spec.0),
                    (None, None) => 0,
                };
                self.skip = Some(if self.trimmed { 0 } else { delay });
                self.left = edit.and_then(|edit| edit.keep(spec.0));
            }
            let skip = self.skip.as_mut().expect("decided above");
            let cut = (*skip).min(frames - lead - tail);
            *skip -= cut;
            let start = lead + cut;
            let mut end = frames - tail;
            if let Some(left) = &mut self.left {
                end = start + (end - start).min(*left);
                *left -= end - start;
            }
            self.range = start * count..end * count;
            if !self.range.is_empty() {
                return Ok(true);
            }
        }
    }
}

fn extension(path: &Path) -> &str {
    path.extension().and_then(|e| e.to_str()).unwrap_or("")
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

    /// Where a sound begins after at least 0.4 s of silence, and where the last sound ends, in seconds. Loudness is
    /// read in windows of a millisecond against the loudest one: under 0.2% is silence, and a start counts when
    /// the sound passes 2% within 30 ms. The start of the audio counts as after silence.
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

fn fallback_wav(
    path: &Path,
    scratch: &Path,
    first: &str,
) -> Result<tempfile::NamedTempFile, String> {
    let Ok(mut ffmpeg) = host::tool("ffmpeg") else {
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

/// Ogg Vorbis at the encoder's default quality (about 160 kbit/s for stereo), given to the encoder in blocks of
/// `ENCODE_BLOCK` frames.
struct VorbisWriter<W: Write> {
    encoder: vorbis_rs::VorbisEncoder<W>,
    block: Vec<Vec<f32>>,
    frames: u64,
}

impl<W: Write> VorbisWriter<W> {
    fn new(rate: u32, channels: usize, out: W) -> Result<Self, String> {
        let rate = NonZeroU32::new(rate).ok_or("no sample rate")?;
        let count = u8::try_from(channels)
            .ok()
            .and_then(NonZeroU8::new)
            .ok_or("invalid channel count")?;
        let encoder = vorbis_rs::VorbisEncoderBuilder::new(rate, count, out)
            .map_err(|e| e.to_string())?
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            encoder,
            block: (0..channels)
                .map(|_| Vec::with_capacity(ENCODE_BLOCK))
                .collect(),
            frames: 0,
        })
    }

    /// Interleaved frames of `count` channels, of which the writer keeps as many as it has.
    fn push_interleaved(&mut self, count: usize, samples: &[f32]) -> Result<(), String> {
        for frame in samples.chunks_exact(count) {
            for (channel, &sample) in self.block.iter_mut().zip(frame) {
                channel.push(sample);
            }
            if self.block[0].len() == ENCODE_BLOCK {
                self.flush()?;
            }
        }
        self.frames += (samples.len() / count) as u64;
        Ok(())
    }

    /// One slice of frames per channel, all of one length.
    fn push(&mut self, channels: &[&[f32]]) -> Result<(), String> {
        let frames = channels.first().map_or(0, |c| c.len());
        let mut at = 0;
        while at < frames {
            let take = (ENCODE_BLOCK - self.block[0].len()).min(frames - at);
            for (out, channel) in self.block.iter_mut().zip(channels) {
                out.extend_from_slice(&channel[at..at + take]);
            }
            at += take;
            if self.block[0].len() == ENCODE_BLOCK {
                self.flush()?;
            }
        }
        self.frames += frames as u64;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        let block: Vec<&[f32]> = self.block.iter().map(Vec::as_slice).collect();
        self.encoder
            .encode_audio_block(&block)
            .map_err(|e| e.to_string())?;
        self.block.iter_mut().for_each(Vec::clear);
        Ok(())
    }

    /// Encode what is left and end the stream: the output, and the frames written.
    fn finish(mut self) -> Result<(W, u64), String> {
        if !self.block[0].is_empty() {
            self.flush()?;
        }
        let out = self.encoder.finish().map_err(|e| e.to_string())?;
        Ok((out, self.frames))
    }
}

/// Decode a file into `dest` as Ogg Vorbis of at most two channels; the seconds it lasts.
fn transcode(path: &Path, dest: &Path) -> Result<f64, String> {
    let mut stream = PcmStream::open_file(path)?;
    let mut writer = None;
    while stream.advance()? {
        let (rate, count) = stream.spec();
        let writer = match &mut writer {
            Some(writer) => writer,
            None => {
                let out = File::create(dest).map_err(|e| e.to_string())?;
                writer.insert(VorbisWriter::new(rate, count.min(2), out)?)
            }
        };
        writer.push_interleaved(count, stream.frames())?;
    }
    let (_, frames) = writer.ok_or("no audio decoded")?.finish()?;
    Ok(frames as f64 / f64::from(stream.spec().0))
}

/// The checksum Ogg pages carry: CRC-32 with the polynomial 0x04c11db7, unreflected, from zero.
fn ogg_crc(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut r = (i as u32) << 24;
            let mut bit = 0;
            while bit < 8 {
                r = if r & 0x8000_0000 == 0 {
                    r << 1
                } else {
                    (r << 1) ^ 0x04c1_1db7
                };
                bit += 1;
            }
            table[i] = r;
            i += 1;
        }
        table
    };
    bytes.iter().fold(0, |crc, &b| {
        (crc << 8) ^ TABLE[usize::from((crc >> 24) as u8 ^ b)]
    })
}

/// Copy an Ogg file page by page while it holds one whole stream: one serial number, its first page marked as the
/// start and its last as the end, nothing after that, and every page complete with a matching checksum.
fn copy_ogg_pages(from: &mut impl BufRead, to: &mut impl Write) -> Option<()> {
    let (mut serial, mut ended) = (None, false);
    while !from.fill_buf().ok()?.is_empty() {
        let mut page = vec![0; 27];
        from.read_exact(&mut page).ok()?;
        let this = u32::from_le_bytes([page[14], page[15], page[16], page[17]]);
        let starts = page[5] & 0x02 != 0;
        if ended
            || !page.starts_with(b"OggS")
            || page[4] != 0
            || starts != serial.is_none()
            || *serial.get_or_insert(this) != this
        {
            return None;
        }
        ended = page[5] & 0x04 != 0;
        let body_at = 27 + usize::from(page[26]);
        page.resize(body_at, 0);
        from.read_exact(&mut page[27..]).ok()?;
        let body: usize = page[27..].iter().map(|&n| usize::from(n)).sum();
        page.resize(body_at + body, 0);
        from.read_exact(&mut page[body_at..]).ok()?;
        let stored = u32::from_le_bytes([page[22], page[23], page[24], page[25]]);
        page[22..26].fill(0);
        if ogg_crc(&page) != stored {
            return None;
        }
        page[22..26].copy_from_slice(&stored.to_le_bytes());
        to.write_all(&page).ok()?;
    }
    ended.then_some(())
}

/// Copy an Ogg Vorbis file as it is when every reader plays it alike: one whole stream of one Vorbis track with one
/// or two channels, which decodes to the end without an error and has no lead-in to cut. The seconds it lasts.
fn copy_vorbis(path: &Path, file: &mut tempfile::NamedTempFile) -> Option<f64> {
    let mut out = io::BufWriter::new(file.as_file_mut());
    copy_ogg_pages(&mut BufReader::new(File::open(path).ok()?), &mut out)?;
    out.flush().ok()?;
    drop(out);
    let mut stream = PcmStream::open_file(file.path()).ok()?;
    let [track] = stream.format.tracks() else {
        return None;
    };
    let params = track_params(track).ok()?;
    if stream.format.format_info().format != FORMAT_ID_OGG
        || params.codec != CODEC_ID_VORBIS
        || !(1..=2).contains(&params.channels.as_ref()?.count())
    {
        return None;
    }
    let mut frames = 0;
    while stream.advance().ok()? {
        frames += stream.frames().len() / stream.spec().1;
    }
    // A reader that ignores the lead-in would start the song late.
    (!stream.trimmed && stream.track.delay.unwrap_or(0) == 0)
        .then(|| frames as f64 / f64::from(stream.spec().0))
}

pub(crate) struct PackAudio {
    pub file: tempfile::NamedTempFile,
    pub seconds: f64,
}

/// The audio as the pack's Ogg Vorbis: a clean Ogg Vorbis file as it is, anything else transcoded, through ffmpeg
/// when the built-in decoders fail on it.
pub(crate) fn prepare_for_pack(path: &Path, scratch: &Path) -> Result<PackAudio, String> {
    let mut file = tempfile::Builder::new()
        .suffix(".ogg")
        .tempfile_in(scratch)
        .map_err(|e| e.to_string())?;
    let ext = extension(path);
    if (ext.eq_ignore_ascii_case("ogg") || ext.eq_ignore_ascii_case("oga"))
        && let Some(seconds) = copy_vorbis(path, &mut file)
    {
        return Ok(PackAudio { file, seconds });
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

/// Decoded audio, one buffer per channel.
#[cfg(test)]
pub(crate) struct Pcm {
    pub rate: u32,
    pub channels: Vec<Vec<f32>>,
}

/// Decode audio held in memory; `ext` is the file ending it would have ("ogg").
#[cfg(test)]
pub(crate) fn decode_bytes(data: Vec<u8>, ext: &str) -> Result<Pcm, String> {
    let mut stream = PcmStream::open(Box::new(io::Cursor::new(data)), ext)?;
    let mut channels = Vec::new();
    while stream.advance()? {
        let count = stream.spec().1;
        channels.resize(count.min(2), Vec::new());
        for frame in stream.frames().chunks_exact(count) {
            for (channel, &sample) in channels.iter_mut().zip(frame) {
                channel.push(sample);
            }
        }
    }
    Ok(Pcm {
        rate: stream.spec().0,
        channels,
    })
}

#[cfg(test)]
pub(crate) fn encode_ogg(pcm: &Pcm) -> Result<Vec<u8>, String> {
    let mut writer = VorbisWriter::new(pcm.rate, pcm.channels.len(), Vec::new())?;
    let channels: Vec<&[f32]> = pcm.channels.iter().map(Vec::as_slice).collect();
    writer.push(&channels)?;
    Ok(writer.finish()?.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where `channels` start to sound, pushed into an envelope `chunk` frames at a time.
    fn onsets(rate: u32, channels: &[Vec<f32>], chunk: usize) -> (Vec<f64>, f64) {
        let mut envelope = Envelope::new(rate);
        let frames = channels[0].len();
        for start in (0..frames).step_by(chunk) {
            let end = (start + chunk).min(frames);
            let block: Vec<Vec<f32>> = channels.iter().map(|c| c[start..end].to_vec()).collect();
            envelope.push(&block);
        }
        envelope.onsets()
    }

    #[test]
    fn onset_uses_final_peak_and_exact_gap_and_lookahead_windows() {
        // windows of 8 frames at 8777 Hz; the loud last partial window is never read
        let mut mono = vec![0.0; 9053 * 8 + 7];
        for (window, level) in [
            (0, 0.01),
            (1, 0.015),
            (2, 0.001),
            (401, 0.5),
            (802, 0.5),
            (8163, 0.01),
            (8192, 0.5),
            (8593, 0.01),
            (8621, 1.0),
            (9022, 0.01),
            (9052, 0.5),
        ] {
            mono[window * 8..(window + 1) * 8].fill(level);
        }
        mono[9053 * 8..].fill(200.0);
        let expected = (
            vec![0.7310014811438988, 7.4403554745357185, 7.832288936994417],
            8.251566594508374,
        );
        let channels = [mono];
        assert_eq!(onsets(8777, &channels, channels[0].len()), expected);
        assert_eq!(onsets(8777, &channels, 65533), expected);
    }

    #[test]
    fn opposite_phase_stereo_has_no_onsets() {
        let channels = [vec![0.8; 8000], vec![-0.8; 8000]];
        assert_eq!(onsets(8000, &channels, 8000), (vec![], 0.0));
    }

    #[test]
    fn sound_starts_are_found_after_silence() {
        // half a second of silence, a tone, a short gap the ear would not call silence, a tone, silence, a tone
        let mut mono = vec![0.0f32; 12000];
        let tone = |mono: &mut Vec<f32>, from: usize, to: usize| {
            (from..to).for_each(|i| mono[i] = if i % 8 < 4 { 0.5 } else { -0.5 })
        };
        tone(&mut mono, 4000, 4800);
        tone(&mut mono, 5600, 6400);
        tone(&mut mono, 10400, 11200);
        assert_eq!(
            onsets(8000, &[mono.clone(), mono], 12000),
            (vec![0.5, 1.3], 1.4)
        );
    }

    #[test]
    fn an_m4a_plays_only_the_frames_its_edit_list_names() {
        // ffmpeg's AAC: 1024 frames of lead-in the edit list skips, then two seconds with clicks at 4000 and 24000
        let pcm =
            decode_bytes(include_bytes!("../tests/fixtures/file.m4a").to_vec(), "m4a").unwrap();
        let mono = &pcm.channels[0];
        let loudest = |from: usize, to: usize| {
            (from..to)
                .max_by(|&a, &b| mono[a].abs().total_cmp(&mono[b].abs()))
                .unwrap()
        };
        assert_eq!(
            (mono.len(), loudest(0, 14_000), loudest(14_000, mono.len())),
            (32_000, 4000, 24_000)
        );
    }

    #[test]
    fn a_vorbis_file_is_copied_only_when_whole() {
        let dir = tempfile::tempdir().unwrap();
        let source = include_bytes!("../tests/fixtures/copy.ogg");
        let whole = dir.path().join("whole.ogg");
        std::fs::write(&whole, source).unwrap();
        let copied = prepare_for_pack(&whole, dir.path()).unwrap();
        assert_eq!(std::fs::read(copied.file.path()).unwrap(), source);
        // the same pages without the end-of-stream mark on the last one
        let mut unended = source.to_vec();
        let (mut last, mut next) = (0, 0);
        while next < unended.len() {
            last = next;
            let body_at = last + 27 + usize::from(unended[last + 26]);
            let body: usize = unended[last + 27..body_at]
                .iter()
                .map(|&n| usize::from(n))
                .sum();
            next = body_at + body;
        }
        unended[last + 5] &= !0x04;
        unended[last + 22..last + 26].fill(0);
        let crc = ogg_crc(&unended[last..]);
        unended[last + 22..last + 26].copy_from_slice(&crc.to_le_bytes());
        let path = dir.path().join("unended.ogg");
        std::fs::write(&path, &unended).unwrap();
        let transcoded = prepare_for_pack(&path, dir.path()).unwrap();
        assert_ne!(std::fs::read(transcoded.file.path()).unwrap(), unended);
    }
}
