//! Independent sample reader for generated and checked-in audio fixtures.

use std::io::ErrorKind;

use symphonia::core::{
    audio::SampleBuffer,
    codecs::{CODEC_TYPE_NULL, DecoderOptions},
    errors::Error,
    formats::FormatOptions,
    io::{MediaSource, MediaSourceStream},
    meta::MetadataOptions,
    probe::Hint,
};

pub(crate) struct FixturePcm {
    pub(crate) sample_rate: u32,
    pub(crate) samples: Vec<f32>,
}

/// Reads interleaved samples directly from the supplied reader. Prefix checks
/// stop after the required packets. Full reads preserve the gapless MP3 edges.
pub(crate) fn decode_fixture_samples(source: impl MediaSource + 'static, max_samples: Option<usize>) -> FixturePcm {
    let stream = MediaSourceStream::new(Box::new(source), Default::default());
    let options = FormatOptions {
        enable_gapless: true,
        ..Default::default()
    };
    let mut format = symphonia::default::get_probe()
        .format(&Hint::new(), stream, &options, &MetadataOptions::default())
        .expect("probe audio fixture")
        .format;
    let track = format
        .tracks()
        .iter()
        .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
        .expect("fixture contains an audio track");
    let track_id = track.id;
    let sample_rate = track.codec_params.sample_rate.expect("fixture sample rate");
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .expect("create audio fixture decoder");

    let mut samples = Vec::new();
    while max_samples.is_none_or(|limit| samples.len() < limit) {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(error)) if error.kind() == ErrorKind::UnexpectedEof => break,
            Err(error) => panic!("read audio fixture packet: {error}"),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = decoder.decode(&packet).expect("decode audio fixture packet");
        if decoded.frames() == 0 {
            continue;
        }
        let mut pcm = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
        pcm.copy_interleaved_ref(decoded);
        samples.extend_from_slice(pcm.samples());
    }
    if let Some(limit) = max_samples {
        samples.truncate(limit);
    }
    FixturePcm { sample_rate, samples }
}
