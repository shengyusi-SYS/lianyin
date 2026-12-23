use std::{
    fs::{self, File},
    io::{Cursor, Read, Seek},
    path::Path,
};

use crate::lyrics::{
    ParsedLyrics,
    embedded::{Field as LyricsField, LyricsTags},
};
use anyhow::{Ok, Result, anyhow};
use image::{DynamicImage, ImageFormat, ImageReader};
use lianyin_share::structs::{
    music::{Music, MusicId, ScrapeStatus},
    resource::ResourceFileVersion,
};
use symphonia::core::{
    codecs::{CODEC_TYPE_MP3, CODEC_TYPE_NULL, DecoderOptions},
    formats::FormatOptions,
    io::{MediaSource, MediaSourceStream},
    meta::{MetadataOptions, MetadataRevision, StandardTagKey},
    probe::{Hint, ProbeResult},
};

/// 默认支持的音频扩展名（小写），后续可通过配置扩展
pub const AUDIO_EXTENSIONS: &[&str] = &["mp3", "flac", "wav", "aac", "m4a", "ogg", "aiff", "aif"];

const DEFAULT_COVER_MAX_DIMENSION: u32 = 1024;
const MUSICLIST_COVER_MAX_DIMENSION: u32 = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MusiclistCoverAsset {
    pub cover_hash: String,
    pub webp_bytes: Vec<u8>,
}

pub fn normalize_audio_format(raw: &str) -> Option<&'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "mp3" | "mpeg" | "mpeg3" => Some("mp3"),
        "flac" => Some("flac"),
        "m4a" | "mp4" | "mp4a" | "isom" => Some("m4a"),
        "aac" | "adts" => Some("aac"),
        "ogg" | "vorbis" => Some("ogg"),
        "opus" => Some("opus"),
        "wav" | "wave" => Some("wav"),
        "aiff" | "aif" => Some("aiff"),
        _ => None,
    }
}

pub fn audio_content_type(format: &str) -> &'static str {
    match normalize_audio_format(format) {
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("m4a") => "audio/mp4",
        Some("aac") => "audio/aac",
        Some("ogg") => "audio/ogg",
        Some("opus") => "audio/opus",
        Some("wav") => "audio/wav",
        Some("aiff") => "audio/aiff",
        _ => "application/octet-stream",
    }
}

/// Probe file content and return the extension preferred for an app-generated path.
///
/// This is deliberately not a persisted container/codec/MIME observation. Those
/// labels may be inputs to the probe, but the return value has only path semantics.
pub fn probe_preferred_audio_extension(path: &Path) -> Result<Option<&'static str>> {
    let file = File::open(path).map_err(|e| anyhow!("Failed to open audio file {}: {}", path.display(), e))?;
    let (_, extension) = probe_local_file(file)?;
    Ok(extension)
}

fn probe_source(source: Box<dyn MediaSource>) -> Result<ProbeResult> {
    Ok(probe_audio_format(source, FormatOptions::default())?)
}

/// Inspect the container and its tracks without creating a sample decoder.
pub fn probe_audio_format(
    source: Box<dyn MediaSource>,
    options: FormatOptions,
) -> std::result::Result<ProbeResult, symphonia::core::errors::Error> {
    let stream = MediaSourceStream::new(source, Default::default());
    symphonia::default::get_probe().format(&Hint::new(), stream, &options, &MetadataOptions::default())
}

fn probe_local_file(mut file: File) -> Result<(ProbeResult, Option<&'static str>)> {
    let mut header = [0_u8; 64];
    let size = file.read(&mut header)?;
    file.rewind()?;
    let probed = probe_source(Box::new(file))?;
    let extension = sniff_audio_format(&header[..size]).or_else(|| probe_codec_extension(&probed));
    Ok((probed, extension))
}

fn probe_codec_extension(probed: &ProbeResult) -> Option<&'static str> {
    let track = probed
        .format
        .tracks()
        .iter()
        .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
        .or_else(|| probed.format.default_track())?;

    let codec_name = symphonia::default::get_codecs()
        .get_codec(track.codec_params.codec)?
        .short_name;
    normalize_audio_format(codec_name)
}

fn sniff_audio_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return Some("wav");
    }

    if bytes.len() >= 12 && &bytes[0..4] == b"FORM" && &bytes[8..12] == b"AIFF" {
        return Some("aiff");
    }

    if bytes.starts_with(b"fLaC") {
        return Some("flac");
    }

    if bytes.starts_with(b"OggS") {
        if bytes.windows(b"OpusHead".len()).any(|window| window == b"OpusHead") {
            return Some("opus");
        }
        return Some("ogg");
    }

    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return Some("m4a");
    }

    if bytes.len() >= 2 && bytes[0] == 0xff && (bytes[1] & 0xf0) == 0xf0 {
        let layer_bits = (bytes[1] >> 1) & 0x03;
        if layer_bits == 0 {
            return Some("aac");
        }
        return Some("mp3");
    }

    if bytes.starts_with(b"ID3") {
        return Some("mp3");
    }

    None
}

/// 检查文件路径是否为支持的音频文件（仅通过扩展名判断）
pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| AUDIO_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
}

/// Phase 1: 从文件路径和 fs::metadata 生成最小可用的 Music 记录
///
/// 不打开文件内容，仅使用文件名和文件系统元数据。
/// 返回的 Music 可立即入库供用户浏览，标题为文件名，duraton=0，无封面。
pub fn get_basic_music_info(file_path: &Path) -> Result<Music> {
    let fs_meta = std::fs::metadata(file_path)
        .map_err(|e| anyhow!("Failed to read file metadata for {}: {}", file_path.display(), e))?;

    Ok(get_basic_music_info_from_version(
        file_path,
        ResourceFileVersion {
            size: fs_meta.len(),
            modified_ns: fs_meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|duration| duration.as_nanos().try_into().ok()),
        },
    ))
}

/// Build a Phase 1 row from the enumeration's observation without another stat.
pub fn get_basic_music_info_from_version(file_path: &Path, version: ResourceFileVersion) -> Music {
    let file_size = version.size;
    let last_modified = version.modified_ns.unwrap_or_default() / 1_000_000_000;

    let extension = file_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let title = extract_title_from_filename(file_path);

    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = title;
    music.meta.file_name = file_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    music.meta.size = file_size;
    music.detail.format = extension;
    music.private.local_path = lianyin_share::normalize_path(file_path);
    music.private.last_modified = last_modified;
    music.private.scrape_status = ScrapeStatus::Pending;

    music
}

/// 从文件名提取标题：去扩展名 → 去 track number 前缀 → trim
fn extract_title_from_filename(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Unknown");
    let chars: Vec<char> = stem.chars().collect();
    let mut i = 0;

    // 跳过前导数字（最多 3 位 track number）
    while i < chars.len() && i < 3 && chars[i].is_ascii_digit() {
        i += 1;
    }

    // 如果找到数字，跳过后续分隔符
    if i > 0 && i < chars.len() {
        let mut j = i;
        while j < chars.len() && matches!(chars[j], ' ' | '.' | '_' | '-') {
            j += 1;
        }
        if j > i && j < chars.len() {
            let title: String = chars[j..].iter().collect();
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }

    stem.trim().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuxiliaryResult<T> {
    NotRequested,
    Ready(T),
    Empty,
    Failed(String),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AuxiliaryRequest {
    pub cover: bool,
    pub lyrics: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrapedMusicMetadata {
    pub music: Music,
    pub embedded_lyrics: Option<ParsedLyrics>,
    pub cover: AuxiliaryResult<Vec<u8>>,
}

/// Extract tags and auxiliary products. Complete-file identity is a separate job.
pub fn scrape_music_metadata(file_path: &Path) -> Result<Music> {
    Ok(scrape_music_metadata_requested(
        file_path,
        MetadataReadDepth::Complete,
        AuxiliaryRequest {
            cover: true,
            lyrics: false,
        },
        lianyin_share::save_cover_to_disk,
    )?
    .music)
}

pub fn scrape_music_metadata_with_lyrics(file_path: &Path) -> Result<ScrapedMusicMetadata> {
    scrape_music_metadata_with_depth(file_path, MetadataReadDepth::Complete)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetadataReadDepth {
    Basic,
    Complete,
}

/// Basic extraction does not walk/decode the audio merely to discover duration.
pub fn scrape_music_metadata_with_depth(file_path: &Path, depth: MetadataReadDepth) -> Result<ScrapedMusicMetadata> {
    scrape_music_metadata_requested(
        file_path,
        depth,
        AuxiliaryRequest {
            cover: true,
            lyrics: true,
        },
        lianyin_share::save_cover_to_disk,
    )
}

#[cfg(test)]
pub(crate) fn scrape_music_metadata_with_cover_writer(
    file_path: &Path,
    save_cover: impl Fn(&str, &[u8]) -> std::io::Result<()>,
) -> Result<ScrapedMusicMetadata> {
    scrape_music_metadata_requested(
        file_path,
        MetadataReadDepth::Complete,
        AuxiliaryRequest {
            cover: true,
            lyrics: true,
        },
        save_cover,
    )
}

fn scrape_music_metadata_requested(
    file_path: &Path,
    depth: MetadataReadDepth,
    request: AuxiliaryRequest,
    save_cover: impl Fn(&str, &[u8]) -> std::io::Result<()>,
) -> Result<ScrapedMusicMetadata> {
    let src = File::open(file_path)?;
    let metadata = src.metadata()?;
    let filename = file_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (probed, extension) = probe_local_file(src)?;
    let mut result = scrape_probed_metadata(probed, filename, metadata.len(), depth, request, save_cover)?;
    result.music.private.last_modified = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    result.music.detail.format = extension
        .or_else(|| normalize_audio_format(&result.music.detail.format))
        .or_else(|| {
            file_path
                .extension()
                .and_then(|e| e.to_str())
                .and_then(normalize_audio_format)
        })
        .unwrap_or("")
        .to_string();
    result.music.private.local_path = lianyin_share::normalize_path(file_path);
    Ok(result)
}

/// Lightweight local move evidence uses tags and known stream properties only.
pub fn scrape_local_move_metadata(path: &Path) -> Result<Music> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (probed, extension) = probe_local_file(file)?;
    let mut music = scrape_probed_metadata(
        probed,
        name,
        size,
        MetadataReadDepth::Basic,
        AuxiliaryRequest::default(),
        |_, _| std::io::Result::Ok(()),
    )?
    .music;
    music.detail.format = extension.unwrap_or("").to_owned();
    music.private.local_path = lianyin_share::normalize_path(path);
    Ok(music)
}

pub struct ExternalMusicMetadata {
    pub music: Music,
    pub embedded_cover: Option<Box<[u8]>>,
}

/// Reuse a picture already held by the tag probe without reading any more data.
pub fn scrape_external_music_metadata(
    source: Box<dyn symphonia::core::io::MediaSource>,
    file_name: String,
    size: u64,
    capture_cover: bool,
) -> Result<ExternalMusicMetadata> {
    let mut probed = probe_source(source)?;
    let embedded_cover = capture_cover.then(|| existing_embedded_cover(&mut probed)).flatten();
    let mut result = scrape_probed_metadata(
        probed,
        file_name,
        size,
        MetadataReadDepth::Basic,
        AuxiliaryRequest::default(),
        |_, _| std::io::Result::Ok(()),
    )?;
    result.music.detail.format = result
        .music
        .meta
        .file_name
        .rsplit_once('.')
        .and_then(|(_, extension)| normalize_audio_format(extension))
        .unwrap_or("")
        .to_owned();
    result.music.meta.cover_hash.clear();
    result.music.meta.album_cover_hash.clear();
    Ok(ExternalMusicMetadata {
        music: result.music,
        embedded_cover,
    })
}

fn existing_embedded_cover(probed: &mut ProbeResult) -> Option<Box<[u8]>> {
    // Keep optional scan work bounded. Larger images remain available to on-demand extraction.
    const MAX_STAGED_COVER_BYTES: usize = 8 * 1024 * 1024;
    fn picture(metadata: &MetadataRevision) -> Option<Box<[u8]>> {
        metadata
            .visuals()
            .iter()
            .find(|visual| !visual.data.is_empty() && visual.data.len() <= MAX_STAGED_COVER_BYTES)
            .map(|visual| visual.data.clone())
    }
    probed
        .metadata
        .get()
        .and_then(|metadata| metadata.current().and_then(picture))
        .or_else(|| probed.format.metadata().current().and_then(picture))
}
/// Extract only requested auxiliary products without publishing files or changing catalog fields.
pub fn extract_auxiliary(
    source: Box<dyn symphonia::core::io::MediaSource>,
    file_name: String,
    size: u64,
    request: AuxiliaryRequest,
) -> Result<ScrapedMusicMetadata> {
    scrape_source_metadata(source, file_name, size, MetadataReadDepth::Basic, request, |_, _| {
        std::result::Result::Ok(())
    })
}

fn scrape_source_metadata(
    source: Box<dyn MediaSource>,
    file_name: String,
    size: u64,
    depth: MetadataReadDepth,
    request: AuxiliaryRequest,
    save_cover: impl Fn(&str, &[u8]) -> std::io::Result<()>,
) -> Result<ScrapedMusicMetadata> {
    scrape_probed_metadata(probe_source(source)?, file_name, size, depth, request, save_cover)
}

fn scrape_probed_metadata(
    mut probed: ProbeResult,
    file_name: String,
    size: u64,
    depth: MetadataReadDepth,
    request: AuxiliaryRequest,
    save_cover: impl Fn(&str, &[u8]) -> std::io::Result<()>,
) -> Result<ScrapedMusicMetadata> {
    let mut music = Music::default();
    music.meta.file_name = file_name;
    let mut cover_data: Option<Vec<u8>> = None;
    let mut cover_failed = false;
    let mut lyrics = request.lyrics.then(LyricsTags::default);
    let mut merge = |revision: &MetadataRevision| {
        let cover = merge_metadata_to_music_fields(&mut music, revision, request.cover, lyrics.as_mut());
        cover_failed |= request.cover && !revision.visuals().is_empty() && cover.is_none();
        if let Some(data) = cover {
            cover_data.get_or_insert(data);
        }
    };
    let header = probed.metadata.get();
    if let Some(revision) = header.as_ref().and_then(|m| m.current()) {
        merge(revision);
    }
    if let Some(revision) = probed.format.metadata().current() {
        merge(revision);
    }

    // 获取 track 信息
    let track = probed
        .format
        .default_track()
        .ok_or_else(|| anyhow!("No default audio track found"))?;
    let codec_params = track.codec_params.clone();
    let track_id = track.id;
    let time_base = track.codec_params.time_base;
    music.detail.bits_per_sample = codec_params.bits_per_sample.unwrap_or_default();
    music.detail.codec = symphonia::default::get_codecs()
        .get_codec(codec_params.codec)
        .map(|codec| codec.short_name.to_ascii_lowercase())
        .unwrap_or_default();

    // 提取 duration 和采样率
    if let (Some(n_frames), Some(sample_rate)) = (codec_params.n_frames, codec_params.sample_rate) {
        music.meta.duration_ms = ((n_frames as f64 / sample_rate as f64) * 1000.0) as u32;
    }
    if let Some(sample_rate) = codec_params.sample_rate {
        music.detail.sample_rate = sample_rate;
    }

    // 从同一个 FormatReader 估算 duration（仅在 n_frames 缺失时）
    // 追踪最后 packet 时间戳，用于 n_frames 缺失时的 duration 估算
    let mut last_packet_ts: u64 = 0;
    let mut last_packet_dur: u64 = 0;

    // 仅在需要估算 duration 时才遍历 packets
    if depth == MetadataReadDepth::Complete && music.meta.duration_ms == 0 {
        let mut decoder = symphonia::default::get_codecs().make(&codec_params, &DecoderOptions::default())?;
        loop {
            let packet = match probed.format.next_packet() {
                std::result::Result::Ok(packet) => packet,
                Err(_) => break,
            };
            if packet.track_id() != track_id {
                continue;
            }
            last_packet_ts = packet.ts;
            last_packet_dur = packet.dur;
            // 尝试解码以推进流（某些格式需要）
            let _ = decoder.decode(&packet);
        }

        if let Some(tb) = time_base {
            let end_time = tb.calc_time(last_packet_ts.saturating_add(last_packet_dur));
            let duration_ms = (end_time.seconds as f64 + end_time.frac) * 1000.0;
            if duration_ms > 0.0 {
                music.meta.duration_ms = duration_ms as u32;
            }
        }
    }

    // 文件大小和 bitrate（hash 计算需要 size）
    music.meta.size = size;
    if music.meta.duration_ms > 0 {
        music.detail.bitrate = ((size as f64 * 8.0) / (music.meta.duration_ms as f64 / 1000.0)) as u32 / 1000;
    }

    // Legacy metadata fingerprint; never used as the complete BLAKE3 content key.
    let hash_input = format!(
        "{}|{}|{}|{}|{}|{}|{}",
        music.meta.title,
        music.meta.artist,
        music.meta.album,
        music.meta.duration_ms,
        music.meta.size,
        music.meta.track_number,
        music.meta.disc_number
    );
    let mut hasher = md5::Context::new();
    hasher.consume(hash_input.as_bytes());
    music.meta.hash = format!("{:X}", hasher.finalize());

    // 不设置 meta.id — 由调用方决定

    let cover = if !request.cover {
        AuxiliaryResult::NotRequested
    } else if let Some(data) = cover_data {
        let cover_hash = format!("{:X}", md5::compute(&data));
        match save_cover(&cover_hash, &data) {
            std::result::Result::Ok(()) => {
                music.meta.cover_hash = cover_hash.clone();
                music.meta.album_cover_hash = cover_hash;
                AuxiliaryResult::Ready(data)
            }
            Err(error) => AuxiliaryResult::Failed(error.to_string()),
        }
    } else if cover_failed {
        AuxiliaryResult::Failed("Failed to decode embedded cover".into())
    } else {
        AuxiliaryResult::Empty
    };
    if let Some(tags) = &mut lyrics
        && codec_params.codec == CODEC_TYPE_MP3
        && header.is_some()
    {
        tags.read_id3(probed.format.into_inner());
    }
    music.private.scrape_status = ScrapeStatus::Completed;
    Ok(ScrapedMusicMetadata {
        music,
        embedded_lyrics: lyrics.and_then(LyricsTags::finish),
        cover,
    })
}

pub fn merge_metadata_to_music(music: &mut Music, metadata: &MetadataRevision) -> Option<Vec<u8>> {
    merge_metadata_to_music_fields(music, metadata, true, None)
}

pub(crate) fn merge_metadata_to_music_fields(
    music: &mut Music,
    metadata: &MetadataRevision,
    include_assets: bool,
    mut lyrics: Option<&mut LyricsTags>,
) -> Option<Vec<u8>> {
    use lianyin_share::structs::music::{ArtistCreditMember, CatalogIdentifier, CatalogIdentifierKind};
    let mut artist_ids = Vec::new();
    let mut album_artist_ids = Vec::new();
    let mut artist_sort_names = Vec::new();
    let mut album_artist_sort_names = Vec::new();
    let tags = metadata.tags();
    let visuals = metadata.visuals();
    let mut cover_data: Option<Vec<u8>> = None;

    for tag in tags {
        if let Some(field) = LyricsField::of(tag) {
            if let Some(lyrics) = lyrics.as_deref_mut() {
                lyrics.push(field, tag.value.to_string().trim_end_matches('\0'));
            }
            continue;
        }
        // RIFF INFO strings may retain their NUL terminator after decoding.
        // Remove only trailing terminators at the common tag boundary; preserve
        // user whitespace and all interior characters.
        let value = tag.value.to_string().trim_end_matches('\0').to_owned();
        if let Some(std_key) = tag.std_key {
            match std_key {
                StandardTagKey::Album => {
                    music.meta.album = value.clone();
                }
                StandardTagKey::AlbumArtist => {
                    music.meta.release.credit.members.push(ArtistCreditMember {
                        name: value.clone(),
                        ..Default::default()
                    });
                    music.meta.album_artist = music
                        .meta
                        .release
                        .credit
                        .members
                        .iter()
                        .map(|member| member.name.as_str())
                        .collect::<Vec<_>>()
                        .join("; ");
                }
                StandardTagKey::Artist => {
                    music.meta.artists.push(value.clone());
                }
                StandardTagKey::SortArtist => artist_sort_names.push(value.clone()),
                StandardTagKey::SortAlbumArtist => album_artist_sort_names.push(value.clone()),
                StandardTagKey::Comment => {
                    music.detail.comment = value.clone();
                }
                StandardTagKey::Composer => {
                    music.detail.composer = value.clone();
                }
                StandardTagKey::OriginalDate => {
                    music.meta.release.original_date = value.clone();
                }
                StandardTagKey::Date | StandardTagKey::ReleaseDate => {
                    music.meta.release.release_date = value.clone();
                    if let Some(year) = parse_year(&value) {
                        music.meta.year = year;
                    }
                }
                StandardTagKey::DiscNumber => {
                    if let Result::Ok(num) = parse_number(&value) {
                        music.meta.disc_number = num;
                    }
                }
                StandardTagKey::TrackTotal => {
                    music.meta.release.track_total = parse_number(&value).ok();
                }
                StandardTagKey::DiscTotal => {
                    music.meta.release.disc_total = parse_number(&value).ok();
                }
                StandardTagKey::MusicBrainzArtistId | StandardTagKey::MusicBrainzAlbumArtistId => {
                    let id = CatalogIdentifier {
                        kind: CatalogIdentifierKind::Artist,
                        authority: "musicbrainz".into(),
                        value: value.clone(),
                    };
                    if std_key == StandardTagKey::MusicBrainzArtistId {
                        artist_ids.push(id);
                    } else {
                        album_artist_ids.push(id);
                    }
                }
                StandardTagKey::MusicBrainzAlbumId
                | StandardTagKey::MusicBrainzReleaseGroupId
                | StandardTagKey::MusicBrainzRecordingId
                | StandardTagKey::MusicBrainzTrackId
                | StandardTagKey::MusicBrainzReleaseTrackId => {
                    let kind = match std_key {
                        StandardTagKey::MusicBrainzAlbumId => CatalogIdentifierKind::Release,
                        StandardTagKey::MusicBrainzReleaseGroupId => CatalogIdentifierKind::ReleaseGroup,
                        StandardTagKey::MusicBrainzReleaseTrackId => CatalogIdentifierKind::ReleaseTrack,
                        _ => CatalogIdentifierKind::Recording,
                    };
                    music.meta.release.identifiers.push(CatalogIdentifier {
                        kind,
                        authority: "musicbrainz".into(),
                        value: value.clone(),
                    });
                }
                StandardTagKey::Genre => {
                    music.meta.genre = value.clone();
                }
                StandardTagKey::Language => {
                    music.detail.language = value.clone();
                }
                StandardTagKey::TrackNumber => {
                    if let Result::Ok(num) = parse_number(&value) {
                        music.meta.track_number = num;
                    }
                }
                StandardTagKey::TrackTitle => {
                    music.meta.title = value.clone();
                }
                StandardTagKey::Lyricist | StandardTagKey::Writer => {
                    music.detail.lyricist = value.clone();
                }
                _ => {
                    // 其他标准标签存入 extra_tags
                    music.detail.extra_tags.insert(format!("{:?}", std_key), value.clone());
                }
            }
        } else {
            if matches!(tag.key.to_ascii_uppercase().as_str(), "ALBUMVERSION" | "RELEASEVERSION") {
                music.meta.release.version = value.clone();
            }
            // 非标准标签存入 extra_tags
            music.detail.extra_tags.insert(tag.key.clone(), value.clone());
        }
    }

    music.meta.artist_credit.members = music
        .meta
        .artists
        .iter()
        .map(|name| ArtistCreditMember {
            name: name.clone(),
            ..Default::default()
        })
        .collect();
    music.meta.artist_credit.display = music.meta.artists.join("; ");
    music.meta.release.credit.display = music.meta.album_artist.clone();
    for (credit, ids) in [
        (&mut music.meta.artist_credit, artist_ids),
        (&mut music.meta.release.credit, album_artist_ids),
    ] {
        if credit.members.len() == ids.len() {
            for (member, id) in credit.members.iter_mut().zip(ids) {
                member.identifiers.push(id);
            }
        } else {
            credit.unassigned_identifiers = ids;
        }
    }

    for (credit, names) in [
        (&mut music.meta.artist_credit, artist_sort_names),
        (&mut music.meta.release.credit, album_artist_sort_names),
    ] {
        if credit.members.len() == names.len() {
            for (member, name) in credit.members.iter_mut().zip(names) {
                member.sort_name = name;
            }
        }
    }

    // 提取封面数据（转为 WebP，但不保存到磁盘）
    for visual in visuals.iter().filter(|_| include_assets) {
        if cover_data.is_none() {
            match convert_cover_to_webp(&visual.data) {
                std::result::Result::Ok(webp_data) => {
                    cover_data = Some(webp_data);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Failed to convert embedded cover to webp");
                }
            }
        }
    }

    // 设置主艺术家和首字母（从 artists 列表的第一个）
    if let Some(first) = music.meta.artists.first() {
        music.meta.artist = first.clone();
        music.meta.artist_letter = first
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default();
    }

    cover_data
}

fn parse_year(s: &str) -> Option<u16> {
    // 尝试提取年份，支持 "2024"、"2024-01-01" 等格式
    let year_str: String = s.chars().take_while(|c| c.is_ascii_digit()).take(4).collect();
    year_str.parse::<u16>().ok()
}

fn parse_number(s: &str) -> Result<u32> {
    // 支持 "1"、"1/10" 等格式，取第一个数字
    let num_str: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    num_str
        .parse::<u32>()
        .map_err(|e| anyhow!("Failed to parse number: {}", e))
}

/// 将封面图片转换为 webp 格式（缩放到最大 1024x1024）
///
/// # Arguments
/// * `data` - 原始图片数据（支持 JPEG、PNG 等常见格式）
///
/// # Returns
/// * `Ok(Vec<u8>)` - webp 格式的图片数据
/// * `Err` - 转换失败时返回错误
pub fn convert_cover_to_webp(data: &[u8]) -> Result<Vec<u8>> {
    convert_cover_to_webp_with_max_dimension(data, DEFAULT_COVER_MAX_DIMENSION)
}

pub fn import_musiclist_cover(path: &Path) -> Result<MusiclistCoverAsset> {
    let data = fs::read(path).map_err(|error| anyhow!("Failed to read selected cover image: {error}"))?;
    let webp_bytes = convert_cover_to_webp_with_max_dimension(&data, MUSICLIST_COVER_MAX_DIMENSION)?;
    let cover_hash = format!("{:X}", md5::compute(&webp_bytes));
    Ok(MusiclistCoverAsset { cover_hash, webp_bytes })
}

fn convert_cover_to_webp_with_max_dimension(data: &[u8], max_dimension: u32) -> Result<Vec<u8>> {
    let reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| anyhow!("Failed to guess image format: {}", e))?;

    let img: DynamicImage = reader.decode().map_err(|e| anyhow!("Failed to decode image: {}", e))?;

    let img = if img.width() > max_dimension || img.height() > max_dimension {
        img.resize(max_dimension, max_dimension, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };

    // image crate 的 webp encoder 仅支持无损编码
    let mut webp_data = Cursor::new(Vec::new());
    img.write_to(&mut webp_data, ImageFormat::WebP)
        .map_err(|e| anyhow!("Failed to encode webp: {}", e))?;

    Ok(webp_data.into_inner())
}

#[allow(unused)]
fn compute_md5(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = md5::Context::new();

    // 创建一个缓冲区，例如 8KB 或 64KB
    let mut buffer = [0; 65536];

    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.consume(&buffer[..count]);
    }

    let result = hasher.finalize();
    Ok(format!("{:X}", result))
}

#[cfg(test)]
mod music_file_name_tests {
    use super::*;

    #[test]
    fn music_file_name_extracts_native_leaf() {
        let dir = tempfile::tempdir().unwrap();
        let mut names = vec!["01 - 夜航.flac", "without-extension"];
        #[cfg(unix)]
        names.push(r"a\b.flac");
        for name in names {
            let path = dir.path().join(name);
            // Synthetic empty WAV: both production metadata entry points read this fixture.
            std::fs::write(
                &path,
                [
                    b'R', b'I', b'F', b'F', 36, 0, 0, 0, b'W', b'A', b'V', b'E', b'f', b'm', b't', b' ', 16, 0, 0, 0,
                    1, 0, 1, 0, 0x44, 0xAC, 0, 0, 0x88, 0x58, 0x01, 0, 2, 0, 16, 0, b'd', b'a', b't', b'a', 0, 0, 0, 0,
                ],
            )
            .unwrap();
            assert_eq!(get_basic_music_info(&path).unwrap().meta.file_name, name);
            assert_eq!(
                scrape_music_metadata_with_cover_writer(&path, |_, _| std::result::Result::Ok(()))
                    .unwrap()
                    .music
                    .meta
                    .file_name,
                name
            );
        }
        assert!(get_basic_music_info(Path::new("")).is_err());
        assert!(scrape_music_metadata_with_cover_writer(Path::new(""), |_, _| std::result::Result::Ok(())).is_err());
    }
}

#[cfg(test)]
mod scan_policy_tests {
    use super::*;
    use std::{
        io::{Seek, SeekFrom},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    // T1: a counting nonseekable source exposes actual parser IO. No audio
    // device or timers; valid MPEG-1 Layer III frames intentionally have no
    // Xing/VBRI duration header, like a live/unknown-length original.
    struct CountedSource {
        inner: Cursor<Vec<u8>>,
        read: Arc<AtomicUsize>,
    }
    impl Read for CountedSource {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(bytes)?;
            self.read.fetch_add(n, Ordering::Relaxed);
            std::io::Result::Ok(n)
        }
    }
    impl Seek for CountedSource {
        fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }
    impl symphonia::core::io::MediaSource for CountedSource {
        fn is_seekable(&self) -> bool {
            false
        }
        fn byte_len(&self) -> Option<u64> {
            None
        }
    }

    #[test]
    fn library_scan_policy_basic_reads_tags_without_duration_eof_walk() {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
        let bytes = frame.repeat(4_000);
        let parse = |depth| {
            let read = Arc::new(AtomicUsize::new(0));
            let source = CountedSource {
                inner: Cursor::new(bytes.clone()),
                read: read.clone(),
            };
            let parsed = scrape_source_metadata(
                Box::new(source),
                "unknown-length.mp3".into(),
                bytes.len() as u64,
                depth,
                AuxiliaryRequest::default(),
                |_, _| std::io::Result::Ok(()),
            )
            .unwrap();
            (parsed.music, read.load(Ordering::Relaxed))
        };
        let (basic, basic_reads) = parse(MetadataReadDepth::Basic);
        assert_eq!(basic.meta.file_name, "unknown-length.mp3");
        assert_eq!(basic.meta.duration_ms, 0, "unknown is allowed after basic extraction");
        assert!(
            basic_reads < bytes.len() / 2,
            "basic mode must not traverse the original"
        );
        let (complete, complete_reads) = parse(MetadataReadDepth::Complete);
        assert!(complete.meta.duration_ms > 100_000);
        assert_eq!(complete_reads, bytes.len());
    }
}

#[cfg(test)]
mod catalog_identification_tests {
    use super::*;
    use lianyin_share::structs::music::CatalogIdentifierKind;
    use symphonia::core::meta::{MetadataBuilder, Tag, Value};

    #[test]
    fn catalog_identification_native_multivalue_credit_dates_and_typed_ids_remain_distinct() {
        let mut builder = MetadataBuilder::new();
        for (key, value) in [
            (StandardTagKey::Artist, "AC/DC"),
            (StandardTagKey::Artist, "Guest feat. Friend"),
            (StandardTagKey::AlbumArtist, "Band"),
            (StandardTagKey::AlbumArtist, "Orchestra"),
            (
                StandardTagKey::MusicBrainzArtistId,
                "11111111-1111-4111-8111-111111111111",
            ),
            (
                StandardTagKey::MusicBrainzAlbumId,
                "22222222-2222-4222-8222-222222222222",
            ),
            (
                StandardTagKey::MusicBrainzReleaseGroupId,
                "33333333-3333-4333-8333-333333333333",
            ),
            (StandardTagKey::Date, "2024-03"),
            (StandardTagKey::OriginalDate, "1999"),
            (StandardTagKey::DiscNumber, "2"),
            (StandardTagKey::TrackNumber, "3"),
            (StandardTagKey::TrackTotal, "12"),
        ] {
            builder.add_tag(Tag::new(Some(key), "synthetic", Value::String(value.into())));
        }
        let mut music = Music::default();
        merge_metadata_to_music(&mut music, &builder.metadata());
        assert_eq!(music.meta.artists, vec!["AC/DC", "Guest feat. Friend"]);
        assert_eq!(
            music
                .meta
                .release
                .credit
                .members
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Band", "Orchestra"]
        );
        assert!(
            music
                .meta
                .artist_credit
                .members
                .iter()
                .all(|m| m.identifiers.is_empty())
        );
        assert_eq!(music.meta.artist_credit.unassigned_identifiers.len(), 1);
        assert_eq!(music.meta.release.release_date, "2024-03");
        assert_eq!(music.meta.release.original_date, "1999");
        assert_eq!(music.meta.year, 2024);
        assert_eq!(
            (
                music.meta.disc_number,
                music.meta.track_number,
                music.meta.release.track_total
            ),
            (2, 3, Some(12))
        );
        assert_eq!(
            music
                .meta
                .release
                .identifiers
                .iter()
                .map(|id| id.kind.clone())
                .collect::<Vec<_>>(),
            vec![CatalogIdentifierKind::Release, CatalogIdentifierKind::ReleaseGroup]
        );
    }
}
