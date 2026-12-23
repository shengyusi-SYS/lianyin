use super::*;

fn signal(frame: usize) -> f32 {
    let time = frame as f64 / 48_000.0;
    (0.31 * (time * 431.0 * std::f64::consts::TAU).sin() + 0.17 * (time * 997.0 * std::f64::consts::TAU).cos()) as f32
}

fn pcm(first: usize, frames: usize, stamp: i64, time: Option<PcmSourceTime>) -> SyncPcmChunk {
    let samples: Arc<[f32]> = (first..first + frames).map(signal).collect();
    let mut chunk = SyncPcmChunk::from_samples(
        SyncTimeval::from_usec(stamp),
        samples,
        SyncSampleFormat::new(48_000, 32, 1),
    );
    chunk.source_time = time;
    chunk
}

fn samples(spans: Vec<DecodedOpusSpan>) -> Vec<f32> {
    spans.into_iter().flat_map(|span| span.samples.to_vec()).collect()
}

// T0: actual CELT packets and the fixed Sendspin decoder. A direct decoder is
// the independent content reference; the observed 120-frame codec lookahead
// supplies the trim oracle, rather than deriving it from packet metadata.
#[test]
fn unified_opus_adapter_trims_finite_head_tail_and_preserves_each_source_interval() {
    let mut encoder = ZoneOpusEncoder::new(1).unwrap();
    let mut chunks = Vec::new();
    encoder
        .push(
            pcm(0, 479, 1_000_000, Some(PcmSourceTime::Advancing(900_000))),
            |chunk| chunks.push(chunk),
        )
        .unwrap();
    encoder
        .push(
            pcm(479, 1_000, 1_009_979, Some(PcmSourceTime::Fixed(850_000))),
            |chunk| chunks.push(chunk),
        )
        .unwrap();
    encoder
        .push(
            pcm(
                1_479,
                173,
                1_030_812,
                Some(PcmSourceTime::Earliest {
                    advancing_us: 950_000,
                    fixed_us: 800_000,
                }),
            ),
            |chunk| chunks.push(chunk),
        )
        .unwrap();
    encoder.finish(|chunk| chunks.push(chunk)).unwrap();
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks.last().unwrap().opus_presented_end_us(), Some(1_034_416));
    let direct = OpusDecoder::new(48_000, 1).unwrap();
    let reference: Vec<_> = chunks
        .iter()
        .flat_map(|chunk| direct.decode(&chunk.data).unwrap().to_vec())
        .collect();
    let mut decoder = OpusOutputDecoder::new(1).unwrap();
    let mut decoded = Vec::new();
    let mut descriptions = Vec::new();
    let mut wire_bytes = 0;
    for (index, chunk) in chunks.iter().enumerate() {
        let wire = chunk.to_opus_wire(index == 0).unwrap();
        wire_bytes += wire.len();
        let received = SyncPcmChunk::from_opus_wire(chunk.timestamp, &wire, chunk.format()).unwrap();
        assert_eq!(
            received.data, chunk.data,
            "transport retains the Zone's compressed packet"
        );
        for span in decoder.decode(&received).unwrap() {
            descriptions.push((span.timestamp_zone_us, span.samples.len(), span.source_time));
            decoded.extend_from_slice(&span.samples);
        }
    }
    assert_eq!(
        decoded.len(),
        1_652,
        "zero padding and codec priming are not media frames"
    );
    assert_eq!(decoded, reference[120..120 + 1_652]);
    assert_eq!(
        descriptions,
        [
            (1_000_000, 479, Some(PcmSourceTime::Advancing(900_000))),
            (1_009_979, 361, Some(PcmSourceTime::Fixed(850_000))),
            (1_017_499, 639, Some(PcmSourceTime::Fixed(850_000))),
            (
                1_030_812,
                173,
                Some(PcmSourceTime::Earliest {
                    advancing_us: 950_000,
                    fixed_us: 800_000
                })
            ),
        ]
    );
    assert!(
        wire_bytes < 1_652 * 4,
        "compressed packets plus metadata remain smaller than PCM"
    );
    assert_eq!(
        descriptions
            .last()
            .map(|(at, frames, _)| at + *frames as i64 * 1_000_000 / 48_000),
        Some(1_034_416)
    );
}

fn correlation(left: &[f32], right: &[f32]) -> f64 {
    assert_eq!(left.len(), right.len());
    let (mut cross, mut a, mut b) = (0.0, 0.0, 0.0);
    for (&left, &right) in left.iter().zip(right) {
        let (left, right) = (f64::from(left), f64::from(right));
        cross += left * right;
        a += left * left;
        b += right * right;
    }
    cross / (a * b).sqrt()
}

#[test]
fn unified_opus_multistream_preserves_speaker_order_and_finite_frames() {
    let frequencies = [401.0, 547.0, 683.0, 63.0, 829.0, 977.0, 1_123.0, 1_269.0];
    let frames = 9_287;
    for channels in [6_usize, 8] {
        let format = SyncSampleFormat::new(OPUS_RATE, 32, channels as u16);
        let tone = |frame: usize, channel: usize| {
            let phase = frame as f64 * frequencies[channel] / f64::from(OPUS_RATE) * std::f64::consts::TAU;
            (0.2 * phase.sin()) as f32
        };
        let mut encoder = ZoneOpusEncoder::new(format.channels).unwrap();
        let mut chunks = Vec::new();
        for first in (0..frames).step_by(OPUS_PACKET_FRAMES) {
            let media = (first..(first + OPUS_PACKET_FRAMES).min(frames))
                .flat_map(|frame| (0..channels).map(move |channel| tone(frame, channel)))
                .collect::<Arc<_>>();
            let stamp = SyncTimeval::from_usec(1_000_000 + frame_us(first as u64).unwrap());
            encoder
                .push(SyncPcmChunk::from_samples(stamp, media, format), |chunk| {
                    chunks.push(chunk)
                })
                .unwrap();
        }
        encoder.finish(|chunk| chunks.push(chunk)).unwrap();
        assert_eq!(
            chunks.last().unwrap().opus_presented_end_us(),
            Some(1_000_000 + frame_us(frames as u64).unwrap()),
        );
        let mut decoder = OpusOutputDecoder::new(format.channels).unwrap();
        let mut decoded = Vec::new();
        let mut transmitted = 0;
        for (index, chunk) in chunks.iter().enumerate() {
            let wire = chunk.to_opus_wire(index == 0).unwrap();
            transmitted += wire.len();
            let received = SyncPcmChunk::from_opus_wire(chunk.timestamp, &wire, format).unwrap();
            decoded.extend(samples(decoder.decode(&received).unwrap()));
        }
        assert_eq!(decoded.len(), frames * channels);
        assert!(transmitted < decoded.len() * size_of::<f32>());
        for channel in 0..channels {
            let actual: Vec<_> = decoded
                .chunks_exact(channels)
                .skip(OPUS_PACKET_FRAMES)
                .map(|frame| frame[channel])
                .collect();
            let expected: Vec<_> = (OPUS_PACKET_FRAMES..frames).map(|frame| tone(frame, channel)).collect();
            let quality = correlation(&actual, &expected);
            assert!(quality > 0.9, "{channels} channels, speaker {channel}: {quality}");
        }
    }
}

// T0: a subscriber joining an existing execution and one recovering a packet
// gap both use the very same four prior compressed packets. Warm-up is decoded
// but never appears in the returned effective samples or source timestamps.
#[test]
fn unified_opus_adapter_join_and_gap_use_bounded_compressed_preroll() {
    let mut encoder = ZoneOpusEncoder::new(1).unwrap();
    let mut chunks = Vec::new();
    for block in 0..12 {
        encoder
            .push(
                pcm(
                    block * 960,
                    960,
                    2_000_000 + block as i64 * 20_000,
                    Some(PcmSourceTime::Advancing(1_900_000 + block as i64 * 20_000)),
                ),
                |chunk| chunks.push(chunk),
            )
            .unwrap();
    }
    encoder.finish(|chunk| chunks.push(chunk)).unwrap();
    let mut sequential = OpusOutputDecoder::new(1).unwrap();
    let expected: Vec<_> = chunks
        .iter()
        .map(|chunk| samples(sequential.decode(chunk).unwrap()))
        .collect();
    let mut joining = OpusOutputDecoder::new(1).unwrap();
    let without = chunks[8].to_opus_wire(false).unwrap();
    let missing = SyncPcmChunk::from_opus_wire(chunks[8].timestamp, &without, chunks[8].format()).unwrap();
    assert!(
        joining.decode(&missing).is_err(),
        "first midstream packet needs actual codec history"
    );
    for (index, include_history) in [(8, true), (9, false), (11, true)] {
        let chunk = &chunks[index];
        let wire = chunk.to_opus_wire(include_history).unwrap();
        let received = SyncPcmChunk::from_opus_wire(chunk.timestamp, &wire, chunk.format()).unwrap();
        let spans = joining.decode(&received).unwrap();
        assert_eq!(
            spans.len(),
            1,
            "contiguous equal-clock source fragments share one renderer buffer"
        );
        assert_eq!(spans[0].timestamp_zone_us, chunk.start_usec());
        let actual = samples(spans);
        assert_eq!(actual.len(), 960, "pre-roll never leaks into the renderer");
        assert!(
            correlation(&actual, &expected[index]) > 0.995,
            "packet {index} is aligned with uninterrupted decoding"
        );
        assert!(
            wire.len() < 8_000,
            "history is bounded to four compressed packets, with no raw samples"
        );
    }
}
