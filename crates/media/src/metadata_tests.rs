use std::{fs, io::Cursor, path::PathBuf};

use crate::metadata::{
    audio_content_type, convert_cover_to_webp, is_audio_file, merge_metadata_to_music, merge_metadata_to_music_fields,
    normalize_audio_format, probe_preferred_audio_extension, scrape_external_music_metadata,
    scrape_local_move_metadata, scrape_music_metadata,
};
use image::{DynamicImage, GenericImageView, ImageFormat, Rgba, RgbaImage};
use symphonia::core::meta::{MetadataBuilder, StandardTagKey, Tag, Value};

fn metadata_builder() -> MetadataBuilder {
    MetadataBuilder::new()
}

fn minimal_wav_bytes() -> Vec<u8> {
    vec![
        0x52, 0x49, 0x46, 0x46, 0x25, 0x00, 0x00, 0x00, 0x57, 0x41, 0x56, 0x45, 0x66, 0x6d, 0x74, 0x20, 0x10, 0x00,
        0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x40, 0x1f, 0x00, 0x00, 0x40, 0x1f, 0x00, 0x00, 0x01, 0x00, 0x08, 0x00,
        0x64, 0x61, 0x74, 0x61, 0x01, 0x00, 0x00, 0x00, 0x80,
    ]
}

fn png_fixture(width: u32, height: u32) -> Vec<u8> {
    let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(width, height, Rgba([32, 64, 128, 255])));
    let mut bytes = Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, ImageFormat::Png)
        .expect("encode generated PNG fixture");
    bytes.into_inner()
}

fn decoded_dimensions(bytes: &[u8]) -> (u32, u32) {
    image::load_from_memory(bytes)
        .expect("decode generated image")
        .dimensions()
}

#[test]
fn musiclist_cover_import_limits_longest_edge_to_4096() {
    let temp_dir = tempfile::tempdir().expect("cover import tempdir");
    for (filename, input, expected) in [
        ("wide.png", (5_000, 10), (4_096, 8)),
        ("tall.png", (10, 5_000), (8, 4_096)),
    ] {
        let path = temp_dir.path().join(filename);
        fs::write(&path, png_fixture(input.0, input.1)).expect("write generated cover");

        let asset = crate::import_musiclist_cover(&path).expect("import generated cover");

        assert_eq!(
            image::guess_format(&asset.webp_bytes).expect("detect imported cover format"),
            ImageFormat::WebP
        );
        assert_eq!(decoded_dimensions(&asset.webp_bytes), expected);
    }
}

#[test]
fn musiclist_cover_import_does_not_upscale_small_image() {
    let temp_dir = tempfile::tempdir().expect("cover import tempdir");
    let path = temp_dir.path().join("small.png");
    fs::write(&path, png_fixture(320, 180)).expect("write generated cover");

    let asset = crate::import_musiclist_cover(&path).expect("import generated cover");

    assert_eq!(
        image::guess_format(&asset.webp_bytes).expect("detect imported cover format"),
        ImageFormat::WebP
    );
    assert_eq!(decoded_dimensions(&asset.webp_bytes), (320, 180));
}

#[test]
fn default_cover_conversion_keeps_1024_limit() {
    let converted = convert_cover_to_webp(&png_fixture(2_048, 20)).expect("convert generated default cover");

    assert_eq!(decoded_dimensions(&converted), (1024, 10));
}

#[test]
fn musiclist_cover_import_hashes_final_webp_bytes() {
    let temp_dir = tempfile::tempdir().expect("cover import tempdir");
    let path = temp_dir.path().join("hash.png");
    fs::write(&path, png_fixture(64, 64)).expect("write generated cover");

    let asset = crate::import_musiclist_cover(&path).expect("import generated cover");

    assert_eq!(asset.cover_hash, format!("{:X}", md5::compute(&asset.webp_bytes)));
}

/// Generate a minimal, legal AIFF container: mono 16-bit PCM, 8 frames at 8 kHz.
fn minimal_aiff_pcm_bytes() -> Vec<u8> {
    let sample_data = [0_u8; 16];
    let form_size = 4 + (8 + 18) + (8 + 8 + sample_data.len()) as u32;
    let mut bytes = Vec::with_capacity(form_size as usize + 8);
    bytes.extend_from_slice(b"FORM");
    bytes.extend_from_slice(&form_size.to_be_bytes());
    bytes.extend_from_slice(b"AIFF");
    bytes.extend_from_slice(b"COMM");
    bytes.extend_from_slice(&18_u32.to_be_bytes());
    bytes.extend_from_slice(&1_u16.to_be_bytes());
    bytes.extend_from_slice(&8_u32.to_be_bytes());
    bytes.extend_from_slice(&16_u16.to_be_bytes());
    bytes.extend_from_slice(&[0x40, 0x0b, 0xfa, 0, 0, 0, 0, 0, 0, 0]);
    bytes.extend_from_slice(b"SSND");
    bytes.extend_from_slice(&(8_u32 + sample_data.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&0_u32.to_be_bytes());
    bytes.extend_from_slice(&0_u32.to_be_bytes());
    bytes.extend_from_slice(&sample_data);
    bytes
}

#[test]
fn is_audio_file_accepts_supported_and_rejects_unsupported_scan_extensions() {
    for extension in [
        "mp3", "flac", "wave", "aac", "m4a", "ogg", "aiff", "aif", "Opus", "oga", "aifc", "adts", "mp2", "ape", "wv",
        "mka", "weba", "m4b", "dsf", "dff",
    ] {
        assert!(is_audio_file(PathBuf::from(format!("track.{extension}")).as_path()));
    }

    for extension in ["wma", "alac", "mp4", "webm"] {
        assert!(!is_audio_file(PathBuf::from(format!("track.{extension}")).as_path()));
    }
}

#[test]
fn t66_format_probe_detects_minimal_wav_payload() {
    let temp_dir = tempfile::tempdir().unwrap();
    let path = temp_dir.path().join("format-probe.mp3");
    fs::write(&path, minimal_wav_bytes()).expect("write wav fixture");

    let detected = probe_preferred_audio_extension(&path).expect("probe should succeed");

    assert_eq!(detected, Some("wav"));
    assert_eq!(scrape_local_move_metadata(&path).unwrap().detail.format, "wav");
}

#[test]
fn aiff_format_probe_detects_container_with_pcm_codec() {
    let temp_dir = tempfile::tempdir().unwrap();
    let path = temp_dir.path().join("aiff-format-probe.aif");
    fs::write(&path, minimal_aiff_pcm_bytes()).expect("write generated AIFF fixture");

    let detected = probe_preferred_audio_extension(&path).expect("AIFF probe should succeed");

    assert_eq!(detected, Some("aiff"));
}

#[test]
fn t66_format_normalize_accepts_only_canonical_names() {
    for format in ["mp3", "flac", "m4a", "aac", "ogg", "opus", "wav"] {
        assert_eq!(normalize_audio_format(format), Some(format));
        assert_eq!(normalize_audio_format(&format.to_uppercase()), Some(format));
    }

    assert_eq!(normalize_audio_format(""), None);
    assert_eq!(normalize_audio_format("video/mp4"), None);
    assert_eq!(normalize_audio_format("totally-unknown-format"), None);
}

#[test]
fn aiff_and_aif_normalize_to_canonical_aiff() {
    for format in ["aiff", "AIFF", "aif", "AIF"] {
        assert_eq!(normalize_audio_format(format), Some("aiff"));
    }
}

#[test]
fn t66_format_content_type_matches_download_contract() {
    let cases = [
        ("mp3", "audio/mpeg"),
        ("flac", "audio/flac"),
        ("m4a", "audio/mp4"),
        ("aac", "audio/aac"),
        ("ogg", "audio/ogg"),
        ("opus", "audio/opus"),
        ("wav", "audio/wav"),
    ];

    for (format, expected) in cases {
        assert_eq!(audio_content_type(format), expected);
    }
}

#[test]
fn aiff_aliases_use_audio_aiff_content_type() {
    assert_eq!(audio_content_type("aiff"), "audio/aiff");
    assert_eq!(audio_content_type("aif"), "audio/aiff");
}

#[test]
fn t66_scrape_metadata_prefers_probe_over_extension() {
    let temp_dir = tempfile::tempdir().unwrap();
    let path = temp_dir.path().join("scrape-format-probe.aac");
    fs::write(&path, minimal_wav_bytes()).expect("write wav fixture with wrong extension");

    let scraped = scrape_music_metadata(&path).expect("scrape should succeed");

    assert_eq!(scraped.detail.format, "wav");
}

#[test]
fn aiff_scrape_records_canonical_container_format() {
    let temp_dir = tempfile::tempdir().unwrap();
    let path = temp_dir.path().join("aiff-scrape.aif");
    fs::write(&path, minimal_aiff_pcm_bytes()).expect("write generated AIFF fixture");

    let scraped = scrape_music_metadata(&path).expect("AIFF scrape should succeed");

    assert_eq!(scraped.detail.format, "aiff");
    assert_eq!(scraped.detail.sample_rate, 8_000);
}

#[test]
fn aiff_external_scrape_reads_seekable_source() {
    let bytes = minimal_aiff_pcm_bytes();
    let size = bytes.len() as u64;

    let scraped = scrape_external_music_metadata(Box::new(Cursor::new(bytes)), "sample.aif".into(), size, false)
        .expect("scrape seekable AIFF fixture");

    assert_eq!(scraped.music.detail.format, "aiff");
    assert_eq!(scraped.music.detail.sample_rate, 8_000);
    assert_eq!(scraped.music.meta.duration_ms, 1);
}

#[test]
fn t66_merge_metadata_ignores_embedded_lyrics_tag() {
    let mut music = lianyin_share::structs::music::Music::default();
    let mut builder = metadata_builder();
    builder.add_tag(Tag::new(
        Some(StandardTagKey::Lyrics),
        "LYRICS",
        Value::from("secret lyrics"),
    ));
    let metadata = builder.metadata();

    merge_metadata_to_music(&mut music, &metadata);

    assert!(
        music.detail.extra_tags.is_empty(),
        "lyrics tag must not be redirected into extra_tags"
    );
    assert_eq!(music.detail.comment, "");
    assert_eq!(music.detail.lyricist, "");
}

#[test]
fn disc_total_tag_does_not_become_disc_number() {
    let mut music = lianyin_share::structs::music::Music::default();
    let mut builder = metadata_builder();
    builder.add_tag(Tag::new(Some(StandardTagKey::DiscTotal), "DISCTOTAL", Value::from("2")));
    let metadata = builder.metadata();

    merge_metadata_to_music(&mut music, &metadata);

    assert_eq!(music.meta.disc_number, 0);
}

#[test]
fn lyrics_merge_metadata_returns_embedded_lyrics_without_music_detail_leakage() {
    use lianyin_share::structs::lyrics::{LyricRole, LyricsFormat};
    let mut music = lianyin_share::structs::music::Music::default();
    let mut builder = metadata_builder();
    builder.add_tag(Tag::new(
        Some(StandardTagKey::Lyrics),
        "LYRICS",
        Value::from("[00:01.20]归途\n[00:01.20]Home\n[00:03.00]归途\n[00:04.00]晚风"),
    ));
    for (key, text) in [
        (
            "SYNCEDLYRICS",
            "[00:01.203]<00:01.203>归<00:01.70>途<00:02>\n[00:03]<00:03>另一版",
        ),
        ("LYRICS_TRANSLATION", "[00:01.20]Home\n[00:03.00]//\n[00:04.00]晚风"),
        ("com.apple.iTunes:LYRICS_ROMANIZATION", "[00:03.00]gui tu"),
    ] {
        builder.add_tag(Tag::new(None, key, Value::from(text)));
    }
    let metadata = builder.metadata();

    let mut lyrics = crate::lyrics::embedded::LyricsTags::default();
    merge_metadata_to_music_fields(&mut music, &metadata, false, Some(&mut lyrics));

    let parsed = lyrics.finish().unwrap();
    assert_eq!(parsed.format, LyricsFormat::Structured);
    assert_eq!(parsed.lines.len(), 3);
    let first = &parsed.lines[0];
    assert_eq!(first.cues[0].start_ms, 1203);
    assert_eq!(first.cues[1].byte_start, 3);
    assert_eq!(first.end_ms, Some(2000));
    assert!(first.translation.is_none());
    assert_eq!(first.variants.len(), 1);
    assert_eq!(first.variants[0].text, "Home");
    assert_eq!(first.variants[0].language, "und");
    assert_eq!(first.variants[0].role, LyricRole::Translation);
    assert!(parsed.lines[1].cues.is_empty());
    assert_eq!(parsed.lines[1].variants.len(), 1);
    assert_eq!(parsed.lines[1].variants[0].role, LyricRole::Pronunciation);
    assert!(parsed.lines[2].variants.is_empty());
    merge_metadata_to_music(&mut music, &metadata);
    assert!(
        music.detail.extra_tags.is_empty(),
        "lyrics tag must not be redirected into extra_tags"
    );
    assert_eq!(music.detail.comment, "");
    assert_eq!(music.detail.lyricist, "");
}

#[test]
fn lyrics_single_synced_field_retains_original_lrc() {
    use crate::lyrics::embedded::{Field, LyricsTags};

    let text = "[00:01.00]<00:01.00>晚<00:01.50>风";
    let mut tags = LyricsTags::default();
    tags.push(Field::Timing, text);
    let parsed = tags.finish().unwrap();
    assert_eq!(parsed.raw_text, text);
    assert_eq!(parsed.lines[0].cues.len(), 2);
}

#[test]
fn lyrics_id3_preserves_roles_and_absolute_syllable_times() {
    use crate::metadata::{AuxiliaryRequest, extract_auxiliary};
    use id3::{
        TagLike, Version,
        frame::{Lyrics, SynchronisedLyrics, SynchronisedLyricsType, TimestampFormat},
    };

    // Synthetic ID3v2.3 and silent MPEG-1 layer III frames, no external files.
    let mut tag = id3::Tag::new();
    for (description, lang, text) in [
        ("", "XXX", "[offset:100]\n[00:01.30]Go now\n[00:05.62]回家"),
        ("translation", "zho", "[00:01.20]快走"),
    ] {
        tag.add_frame(Lyrics {
            description: description.into(),
            lang: lang.into(),
            text: text.into(),
        });
    }
    tag.add_frame(SynchronisedLyrics {
        lang: "XXX".into(),
        timestamp_format: TimestampFormat::Ms,
        content_type: SynchronisedLyricsType::Lyrics,
        description: String::new(),
        content: vec![
            (1203, "Go".into()),
            (1700, " now".into()),
            (5520, "\n回".into()),
            (5780, "家".into()),
        ],
    });
    let mut bytes = Vec::new();
    tag.write_to(&mut bytes, Version::Id3v23).unwrap();
    let mut frame = [0u8; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
    bytes.extend(frame.repeat(4));
    let size = bytes.len() as u64;
    let parsed = extract_auxiliary(
        Box::new(Cursor::new(bytes)),
        String::new(),
        size,
        AuxiliaryRequest {
            cover: false,
            lyrics: true,
        },
    )
    .unwrap()
    .embedded_lyrics
    .unwrap();
    let first = &parsed.lines[0];
    assert_eq!(first.text, "Go now");
    assert_eq!(first.start_ms, 1200);
    assert_eq!(first.cues[0].start_ms, 1203);
    assert_eq!(first.variants[0].language, "zho");
    assert_eq!(first.variants[0].text, "快走");
    assert_eq!(parsed.lines[1].cues[1].byte_start, 3);
    assert_eq!(parsed.lines[1].cues[1].end_ms, None);
}

// T1: generated FLAC metadata is parsed by the real demuxer; the cover sink is isolated.
fn embedded_metadata_fixture(title: &str, lyrics: &str, picture: &[u8]) -> Vec<u8> {
    fn block(out: &mut Vec<u8>, kind: u8, data: &[u8]) {
        out.push(kind);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes()[1..]);
        out.extend_from_slice(data);
    }
    let mut out = b"fLaC".to_vec();
    let mut stream = vec![0; 34];
    stream[..4].copy_from_slice(&[0x10, 0, 0x10, 0]);
    let info = (44100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 44100;
    stream[10..18].copy_from_slice(&info.to_be_bytes());
    block(&mut out, 0, &stream);
    let tags: Vec<String> = [("TITLE", title), ("LYRICS", lyrics)]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    let mut comments = 0u32.to_le_bytes().to_vec();
    comments.extend_from_slice(&(tags.len() as u32).to_le_bytes());
    for tag in tags {
        comments.extend_from_slice(&(tag.len() as u32).to_le_bytes());
        comments.extend_from_slice(tag.as_bytes());
    }
    block(&mut out, if picture.is_empty() { 0x84 } else { 4 }, &comments);
    if !picture.is_empty() {
        let mut data = 3u32.to_be_bytes().to_vec();
        data.extend_from_slice(&9u32.to_be_bytes());
        data.extend_from_slice(b"image/png");
        for value in [0u32, 1, 1, 32, 0, picture.len() as u32] {
            data.extend_from_slice(&value.to_be_bytes());
        }
        data.extend_from_slice(picture);
        block(&mut out, 0x86, &data);
    }
    // One stereo constant-silence frame, 4096 samples at 44.1 kHz / 16 bit.
    let mut frame = vec![0xff, 0xf8, 0xc9, 0x18, 0];
    let mut crc8 = 0u8;
    for byte in &frame {
        crc8 ^= byte;
        for _ in 0..8 {
            crc8 = if crc8 & 0x80 != 0 { (crc8 << 1) ^ 7 } else { crc8 << 1 };
        }
    }
    frame.push(crc8);
    frame.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let mut crc16 = 0u16;
    for byte in &frame {
        crc16 ^= (*byte as u16) << 8;
        for _ in 0..8 {
            crc16 = if crc16 & 0x8000 != 0 {
                (crc16 << 1) ^ 0x8005
            } else {
                crc16 << 1
            };
        }
    }
    frame.extend_from_slice(&crc16.to_be_bytes());
    out.extend_from_slice(&frame);
    out
}

#[test]
fn embedded_metadata_refresh_changes_cover_and_clears_removed_tags() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("track.flac");
    let first_picture = png_fixture(1, 1);
    let second_picture = png_fixture(2, 2);
    fs::write(
        &path,
        embedded_metadata_fixture("First", "[00:00.00]First", &first_picture),
    )
    .unwrap();
    let first = super::metadata::scrape_music_metadata_with_cover_writer(&path, |_, _| Ok(())).unwrap();
    fs::write(
        &path,
        embedded_metadata_fixture("Later", "[00:00.00]Later", &second_picture),
    )
    .unwrap();
    let later = super::metadata::scrape_music_metadata_with_cover_writer(&path, |_, _| Ok(())).unwrap();
    assert_eq!(later.music.meta.title, "Later");
    assert_eq!(later.embedded_lyrics.unwrap().raw_text, "[00:00.00]Later");
    assert_ne!(first.music.meta.cover_hash, later.music.meta.cover_hash);
    fs::write(&path, embedded_metadata_fixture("", "", &[])).unwrap();
    let removed = super::metadata::scrape_music_metadata_with_cover_writer(&path, |_, _| Ok(())).unwrap();
    assert!(removed.embedded_lyrics.is_none());
    assert!(removed.music.meta.cover_hash.is_empty());
    assert_ne!(removed.music.meta.title, "Later");
}

#[test]
fn e10_auxiliary_metadata_survives_cover_failure_and_retries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("track.flac");
    fs::write(&path, embedded_metadata_fixture("Title", "", &png_fixture(1, 1))).unwrap();
    let parsed = super::metadata::scrape_music_metadata_with_cover_writer(&path, |_, _| {
        Err(std::io::Error::other("test cover sink failed"))
    })
    .unwrap();
    assert_eq!(parsed.music.meta.title, "Title");
    assert!(matches!(parsed.cover, super::metadata::AuxiliaryResult::Failed(_)));
    fs::write(&path, embedded_metadata_fixture("Title", "", b"invalid image")).unwrap();
    let broken = super::metadata::scrape_music_metadata_with_cover_writer(&path, |_, _| Ok(())).unwrap();
    assert_eq!(broken.music.meta.title, "Title");
    assert!(matches!(broken.cover, super::metadata::AuxiliaryResult::Failed(_)));
    fs::write(
        &path,
        embedded_metadata_fixture("Title", "[00:00.00]Still here", &png_fixture(1, 1)),
    )
    .unwrap();
    let retry = super::metadata::scrape_music_metadata_with_cover_writer(&path, |_, _| Ok(())).unwrap();
    assert!(matches!(retry.cover, super::metadata::AuxiliaryResult::Ready(_)));
    assert_eq!(retry.embedded_lyrics.unwrap().raw_text, "[00:00.00]Still here");
    let file = fs::File::open(&path).unwrap();
    let size = file.metadata().unwrap().len();
    let tags =
        super::metadata::scrape_external_music_metadata(Box::new(file), "track.flac".into(), size, true).unwrap();
    assert_eq!(tags.embedded_cover.as_deref(), Some(png_fixture(1, 1).as_slice()));
    assert!(tags.music.meta.cover_hash.is_empty());
}

// FFmpeg anullsrc, 48 kHz stereo. MKV uses millisecond ticks and ADTS starts with ID3.
#[test]
fn original_container_and_track_clock_survive_publication() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.part");
    fs::write(&path, include_bytes!("metadata/fixtures/opus.mka")).unwrap();
    let music = scrape_local_move_metadata(&path).unwrap();
    assert_eq!(music.detail.codec, "opus");
    assert_eq!(music.detail.bits_per_sample, 0);
    assert!(
        (1200..=1210).contains(&music.meta.duration_ms),
        "{}",
        music.meta.duration_ms
    );
    assert_eq!(probe_preferred_audio_extension(&path).unwrap(), Some("mka"));

    fs::write(&path, include_bytes!("metadata/fixtures/tagged.aac")).unwrap();
    assert_eq!(probe_preferred_audio_extension(&path).unwrap(), Some("aac"));
}
