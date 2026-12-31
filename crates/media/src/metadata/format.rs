use super::collection;
use anyhow::Result;
use std::{fs::File, io::Read, path::Path};
use symphonia::core::{
    audio::SignalSpec,
    codecs::{CODEC_TYPE_AAC, CODEC_TYPE_ALAC, CODEC_TYPE_NULL, CODEC_TYPE_OPUS, CodecParameters},
    errors::Error,
    formats::{FormatOptions, Track},
    io::{MediaSource, MediaSourceStream, SeekBuffered},
    meta::MetadataOptions,
    probe::{Hint, ProbeResult},
};

/// Canonical audio suffix, MIME and alternative file suffixes. Mixed-use
/// containers need a track check and never qualify by filename alone.
const FORMATS: &[(&str, &str, &[&str])] = &[
    ("mp3", "audio/mpeg", &[]),
    ("mp2", "audio/mpeg", &[]),
    ("ape", "audio/x-ape", &[]),
    ("wv", "audio/x-wavpack", &[]),
    ("dsf", "audio/x-dsf", &[]),
    ("dff", "audio/x-dff", &[]),
    ("flac", "audio/flac", &[]),
    ("m4a", "audio/mp4", &[]),
    ("m4b", "audio/mp4", &[]),
    ("aac", "audio/aac", &["adts"]),
    ("ogg", "audio/ogg", &["oga"]),
    ("opus", "audio/opus", &[]),
    ("wav", "audio/wav", &["wave"]),
    ("aiff", "audio/aiff", &["aif"]),
    ("aifc", "audio/aiff", &[]),
    ("mka", "audio/x-matroska", &[]),
    ("weba", "audio/webm", &[]),
];

fn file_format(extension: &str) -> Option<(&'static str, &'static str)> {
    FORMATS.iter().find_map(|&(name, mime, aliases)| {
        (name.eq_ignore_ascii_case(extension) || aliases.iter().any(|alias| alias.eq_ignore_ascii_case(extension)))
            .then_some((name, mime))
    })
}

pub fn normalize_audio_format(raw: &str) -> Option<&'static str> {
    let raw = raw.trim();
    file_format(raw)
        .map(|(name, _)| name)
        .or_else(|| match raw.to_ascii_lowercase().as_str() {
            "mpeg" | "mpeg3" => Some("mp3"),
            "mp4" | "mp4a" | "isom" => Some("m4a"),
            "webm" => Some("weba"),
            "vorbis" => Some("ogg"),
            _ => None,
        })
}

pub fn audio_content_type(format: &str) -> &'static str {
    normalize_audio_format(format)
        .and_then(file_format)
        .map_or("application/octet-stream", |(_, mime)| mime)
}

/// Discovery must stay metadata-only, including WebDAV listings.
pub fn audio_file_format(path: &Path) -> Option<&'static str> {
    file_format(path.extension()?.to_str()?).map(|(name, _)| name)
}

pub fn is_audio_file(path: &Path) -> bool {
    audio_file_format(path).is_some()
}

/// Only explicit opens can request a track probe for mixed-use containers.
pub fn can_open_audio_file(path: &Path) -> bool {
    if is_audio_file(path) {
        return true;
    }
    if !path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("mp4") || s.eq_ignore_ascii_case("webm"))
    {
        return false;
    }
    File::open(path)
        .ok()
        .and_then(|file| {
            let stream = MediaSourceStream::new(Box::new(file), Default::default());
            probe_audio_format(stream).ok()
        })
        .is_some_and(|probe| {
            let tracks = probe.format.tracks();
            !tracks.is_empty()
                && tracks.iter().all(|track| {
                    track.codec_params.codec != CODEC_TYPE_NULL && track.codec_params.sample_rate.is_some()
                })
        })
}

/// Select a publication suffix from the original container before falling back
/// to the codec. An ID3 header can precede both ADTS and MPEG audio.
pub fn probe_preferred_audio_extension(path: &Path) -> Result<Option<&'static str>> {
    let (reader, extension) = AudioStream::open(Box::new(File::open(path)?))?;
    // Validate the file with the same rules as discovery. Publishing a copy
    // does not need optional ID3 data, artwork or a second trip to its tail.
    match reader {
        AudioStream::Dsd(mut stream) => {
            super::dsd::Header::read(&mut stream)?;
        }
        AudioStream::Ape(mut stream) => collection::validate_ape(&mut stream)?,
        AudioStream::WavPack(mut stream) => collection::validate_wavpack(&mut stream)?,
        AudioStream::Demuxed(_) => {}
    }
    Ok(extension)
}

pub(super) enum Probe {
    Demuxed(ProbeResult),
    Collection(collection::CollectionMetadata),
}

/// Keep the original stream positioned at the header for readers outside
/// Symphonia. No second open or extra Range for format selection.
pub enum AudioStream {
    Ape(MediaSourceStream),
    Dsd(MediaSourceStream),
    WavPack(MediaSourceStream),
    Demuxed(ProbeResult),
}

impl AudioStream {
    pub fn open(source: Box<dyn MediaSource>) -> Result<(Self, Option<&'static str>), Error> {
        let mut stream = MediaSourceStream::new(source, Default::default());
        let mut header = [0; 64];
        let size = stream.read(&mut header)?;
        stream.seek_buffered(0);
        let extension = container_extension(&header[..size]);
        let reader = match extension {
            Some("dsf" | "dff") => Self::Dsd(stream),
            Some("ape") => Self::Ape(stream),
            // Lofty reports the storage byte width for DSD-in-WavPack too.
            Some("wv") if size < 32 || header[27] & 0x80 != 0 => {
                return Err(Error::Unsupported("Expected PCM WavPack"));
            }
            Some("wv") => Self::WavPack(stream),
            _ => {
                let probe = probe_audio_format(stream)?;
                let suffix =
                    extension.or_else(|| normalize_audio_format(codec_name(&audio_track(&probe)?.codec_params)?));
                return Ok((Self::Demuxed(probe), suffix));
            }
        };
        Ok((reader, extension))
    }
}

pub(super) fn probe_source(source: Box<dyn MediaSource>, cover: bool) -> Result<(Probe, Option<&'static str>)> {
    let (reader, extension) = AudioStream::open(source)?;
    let probe = match reader {
        AudioStream::Demuxed(probe) => Probe::Demuxed(probe),
        AudioStream::Dsd(mut stream) => Probe::Collection(super::dsd::metadata(&mut stream)?),
        AudioStream::Ape(mut stream) => Probe::Collection(collection::read_ape(&mut stream, cover)?),
        AudioStream::WavPack(mut stream) => Probe::Collection(collection::read_wavpack(&mut stream, cover)?),
    };
    Ok((probe, extension))
}

fn probe_audio_format(stream: MediaSourceStream) -> Result<ProbeResult, Error> {
    let options = FormatOptions {
        enable_gapless: true,
        ..Default::default()
    };
    symphonia::default::get_probe().format(&Hint::new(), stream, &options, &MetadataOptions::default())
}

pub fn audio_track(probe: &ProbeResult) -> Option<&Track> {
    probe
        .format
        .tracks()
        .iter()
        .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
        .or_else(|| probe.format.default_track())
}

pub fn codec_name(params: &CodecParameters) -> Option<&'static str> {
    if params.codec == CODEC_TYPE_OPUS {
        // Symphonia demuxes Opus but the decoder belongs to GStreamer.
        return Some("opus");
    }
    symphonia::default::get_codecs()
        .get_codec(params.codec)
        .map(|codec| codec.short_name)
}

/// Some MP4 tracks have no channel mask and use zero in the 16.16 rate
/// field for rates above 65,535 Hz. Symphonia initializes the signal spec
/// from the AAC/ALAC configuration before any packet is decoded.
fn config_signal(params: &CodecParameters) -> Option<SignalSpec> {
    if !matches!(params.codec, CODEC_TYPE_AAC | CODEC_TYPE_ALAC) || params.extra_data.is_none() {
        return None;
    }
    let decoder = symphonia::default::get_codecs()
        .make(params, &Default::default())
        .ok()?;
    Some(*decoder.last_decoded().spec())
}

pub(super) fn sample_rate(params: &CodecParameters) -> Option<u32> {
    params
        .sample_rate
        .filter(|rate| *rate != 0)
        .or_else(|| config_signal(params).map(|spec| spec.rate))
}

/// Decoded clock and channel order. A source bit depth, when known, refers
/// to the original PCM, not the format used to transport it to an output.
#[derive(Clone, Copy, Debug)]
pub struct FileFormat {
    pub rate_hz: u32,
    pub channels: u16,
    pub layout: Option<symphonia::core::audio::Channels>,
    pub source_bits: Option<u32>,
}

impl FileFormat {
    /// A missing duration is valid for sequential playback. Distributed
    /// readers require a finite clock and may fill it from a verified copy.
    pub fn from_track(params: &CodecParameters, known_rate: u32) -> Option<(Self, u64)> {
        let signal = track_signal(params, known_rate)?;
        let channels = signal.channels.count();
        if signal.rate < 50 || !(1..=usize::from(u8::MAX)).contains(&channels) {
            return None;
        }
        let duration_ms = params
            .n_frames
            .and_then(|ticks| track_duration_ms(params, ticks))
            .unwrap_or_default();
        Some((
            Self {
                rate_hz: signal.rate,
                channels: channels as u16,
                layout: Some(signal.channels),
                source_bits: source_bit_depth(params),
            },
            duration_ms,
        ))
    }
}

/// Matroska can declare only a layout. Do not infer stereo for unknown tracks.
fn track_signal(params: &CodecParameters, known_rate: u32) -> Option<SignalSpec> {
    let channels = params
        .channels
        .or_else(|| params.channel_layout.map(|value| value.into_channels()));
    match channels {
        Some(channels) => Some(SignalSpec::new(sample_rate(params).unwrap_or(known_rate), channels)),
        None => config_signal(params),
    }
}

/// A demuxer can report the decoder's float width for Opus, even though
/// the compressed bitstream carries no fixed PCM sample width.
pub(super) fn source_bit_depth(params: &CodecParameters) -> Option<u32> {
    use symphonia::core::codecs::{CODEC_TYPE_MP1, CODEC_TYPE_MP2, CODEC_TYPE_MP3, CODEC_TYPE_VORBIS};
    match params.codec {
        CODEC_TYPE_AAC | CODEC_TYPE_MP1 | CODEC_TYPE_MP2 | CODEC_TYPE_MP3 | CODEC_TYPE_OPUS | CODEC_TYPE_VORBIS => None,
        _ => params.bits_per_sample,
    }
}

/// Matroska ticks in particular need not count PCM samples.
pub(super) fn track_duration_ms(params: &CodecParameters, ticks: u64) -> Option<u64> {
    let (num, den) = match params.time_base {
        Some(base) => (base.numer, base.denom),
        None => (1, params.sample_rate?),
    };
    let millis = (u128::from(ticks) * u128::from(num) * 1000).checked_div(u128::from(den))?;
    millis.try_into().ok()
}

fn container_extension(bytes: &[u8]) -> Option<&'static str> {
    match bytes.get(..4)? {
        b"RIFF" if bytes.get(8..12)? == b"WAVE" => Some("wav"),
        b"FORM" if bytes.get(8..12)? == b"AIFF" => Some("aiff"),
        b"FORM" if bytes.get(8..12)? == b"AIFC" => Some("aifc"),
        b"wvpk" => Some("wv"),
        b"MAC " => Some("ape"),
        b"DSD " => Some("dsf"),
        b"FRM8" if bytes.get(12..16)? == b"DSD " => Some("dff"),
        b"fLaC" => Some("flac"),
        b"OggS" if bytes.windows(8).any(|data| data == b"OpusHead") => Some("opus"),
        b"OggS" => Some("ogg"),
        b"\x1a\x45\xdf\xa3" if bytes.windows(4).any(|data| data == b"webm") => Some("weba"),
        b"\x1a\x45\xdf\xa3" => Some("mka"),
        _ if bytes.get(4..8)? == b"ftyp" && bytes.get(8..12)? == b"M4B " => Some("m4b"),
        _ if bytes.get(4..8)? == b"ftyp" => Some("m4a"),
        _ => None,
    }
}
