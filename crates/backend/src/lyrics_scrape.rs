use std::io::Read;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use lianyin_media::{
    LyricsCandidate, LyricsCandidateContent, ParsedLyrics, lyrics::select_lyrics, parse_lyrics_candidate,
};
use lianyin_share::structs::{
    lyrics::{LyricsSource, LyricsStatus},
    music::MusicId,
};

use crate::db::sqlite_store::MusicLyricsRow;

struct LyricsScrapeCandidate {
    parsed: ParsedLyrics,
    sidecar_path: String,
    sidecar_mtime_ms: u64,
    sidecar_size: u64,
}

pub(crate) fn build_music_lyrics_row_for_path(
    music_id: MusicId,
    music_path: &Path,
    embedded_lyrics: Option<ParsedLyrics>,
) -> Result<Option<MusicLyricsRow>> {
    let mut candidates = Vec::new();
    let mut read_error = None;
    for &(extension, source) in lianyin_media::lyrics::SIDECAR_LYRICS {
        if let Err(error) = push_sidecar_lyrics_candidate(&mut candidates, music_path, extension, source) {
            read_error = Some(error);
        }
    }
    if let Some(parsed) = embedded_lyrics {
        candidates.push(LyricsScrapeCandidate {
            parsed,
            sidecar_path: String::new(),
            sidecar_mtime_ms: 0,
            sidecar_size: 0,
        });
    }
    let row = select_lyrics(candidates, |candidate| &candidate.parsed).map(|candidate| MusicLyricsRow {
        sidecar_path: candidate.sidecar_path,
        sidecar_mtime_ms: candidate.sidecar_mtime_ms,
        sidecar_size: candidate.sidecar_size,
        ..build_music_lyrics_row(music_id, candidate.parsed)
    });
    if let Some(error) = read_error
        && !row
            .as_ref()
            .is_some_and(|r| matches!(r.status(), LyricsStatus::Synced | LyricsStatus::Plain))
    {
        return Err(error);
    }
    Ok(row)
}

pub(crate) fn build_music_lyrics_row(music_id: MusicId, parsed: ParsedLyrics) -> MusicLyricsRow {
    let raw_text = match parsed.status {
        LyricsStatus::Synced | LyricsStatus::Plain | LyricsStatus::ParseFailed => parsed.raw_text,
        _ => String::new(),
    };
    let source = if matches!(parsed.status, LyricsStatus::Unsupported) {
        LyricsSource::Sentinel
    } else {
        parsed.source
    };

    MusicLyricsRow {
        music_id,
        format: parsed.format,
        source,
        raw_size: parsed.raw_size as u64,
        content_hash: parsed.content_hash,
        parse_status: parsed.parse_status,
        last_error: parsed.last_error.unwrap_or_default(),
        sidecar_path: String::new(),
        sidecar_mtime_ms: 0,
        sidecar_size: 0,
        updated_at_ms: current_time_millis(),
        raw_text,
    }
}

fn push_sidecar_lyrics_candidate(
    candidates: &mut Vec<LyricsScrapeCandidate>,
    music_path: &Path,
    extension: &str,
    source: LyricsSource,
) -> Result<()> {
    let sidecar_path = music_path.with_extension(extension);
    let metadata = match std::fs::metadata(&sidecar_path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    std::fs::File::open(&sidecar_path)?
        .take(lianyin_media::lyrics::MAX_LYRICS_BODY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    candidates.push(LyricsScrapeCandidate {
        parsed: parse_lyrics_candidate(LyricsCandidate {
            content: LyricsCandidateContent::Bytes(&bytes),
            source,
            path_extension: Some(extension),
            embedded_hint: None,
        }),
        sidecar_path: lianyin_share::normalize_path(&sidecar_path),
        sidecar_mtime_ms: metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0),
        sidecar_size: metadata.len(),
    });
    Ok(())
}

fn current_time_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use lianyin_media::ParsedLyrics;
    use lianyin_share::structs::{
        lyrics::{LyricsFormat, LyricsParseStatus, LyricsSource, LyricsStatus},
        music::MusicId,
    };

    #[test]
    fn lyrics_scrape_candidate_prefers_lrc_sidecar_over_vtt_and_embedded() {
        let temp_dir = std::env::temp_dir().join(format!("lianyin-lyrics-candidates-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&temp_dir).unwrap();
        let audio_path = temp_dir.join("song.flac");
        let lrc_path = temp_dir.join("song.lrc");
        let vtt_path = temp_dir.join("song.vtt");
        fs::write(&audio_path, b"not-audio").unwrap();
        fs::write(&lrc_path, "[00:01.00]lrc line").unwrap();
        fs::write(&vtt_path, "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nvtt line\n").unwrap();

        let row = super::build_music_lyrics_row_for_path(
            MusicId::new(),
            &audio_path,
            Some(ParsedLyrics::from_text(
                LyricsSource::Embedded,
                "[00:01.00]embedded line",
            )),
        )
        .unwrap()
        .expect("lyrics row");

        assert_eq!(row.format, LyricsFormat::Lrc);
        assert_eq!(row.source, LyricsSource::SidecarLrc);
        assert_eq!(row.raw_text, "[00:01.00]lrc line");

        fs::write(temp_dir.join("song.elrc"), "[00:01.00]<00:01.00>晚<00:02.00>风").unwrap();
        let ttml_path = temp_dir.join("song.ttml");
        fs::write(&ttml_path, include_str!("../../media/tests/fixtures/lyrics.ttml")).unwrap();
        let read = || {
            let row = super::build_music_lyrics_row_for_path(row.music_id.clone(), &audio_path, None)
                .unwrap()
                .unwrap();
            row.project_music_lyrics(row.music_id.clone(), row.music_id.clone())
        };
        let document = read();
        assert_eq!(document.format, LyricsFormat::Ttml);
        assert_eq!(document.lines[0].variants[0].text, "初见");
        fs::remove_file(&ttml_path).unwrap();
        fs::create_dir(&ttml_path).unwrap();
        let document = read();
        assert_eq!(document.format, LyricsFormat::Lrc);
        assert_eq!(document.lines[0].cues.len(), 2);
        // A timed excerpt cannot displace the rest of the matching lyrics.
        fs::write(&lrc_path, "[00:01.003]晚风\n[00:03.00]归途").unwrap();
        let document = read();
        assert_eq!(document.lines[1].text, "归途");
        fs::remove_dir_all(&temp_dir).ok();
    }

    #[test]
    fn lyrics_scrape_candidate_falls_back_to_vtt_when_lrc_is_invalid() {
        let temp_dir = std::env::temp_dir().join(format!("lianyin-lyrics-fallback-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&temp_dir).unwrap();
        let audio_path = temp_dir.join("song.flac");
        fs::write(&audio_path, b"not-audio").unwrap();
        fs::write(temp_dir.join("song.lrc"), "not timed").unwrap();
        fs::write(
            temp_dir.join("song.vtt"),
            "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nvtt line\n",
        )
        .unwrap();

        let row = super::build_music_lyrics_row_for_path(MusicId::new(), &audio_path, None)
            .unwrap()
            .expect("lyrics row");

        assert_eq!(row.format, LyricsFormat::Vtt);
        assert_eq!(row.source, LyricsSource::SidecarVtt);
        assert!(row.raw_text.contains("vtt line"));
        fs::remove_dir_all(&temp_dir).ok();
    }

    #[test]
    fn lyrics_scrape_candidate_uses_embedded_plain_when_no_sidecar_exists() {
        let temp_dir = std::env::temp_dir().join(format!("lianyin-lyrics-embedded-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&temp_dir).unwrap();
        let audio_path = temp_dir.join("song.flac");
        fs::write(&audio_path, b"not-audio").unwrap();

        let row = super::build_music_lyrics_row_for_path(
            MusicId::new(),
            &audio_path,
            Some(ParsedLyrics::from_text(LyricsSource::Embedded, "plain embedded lyrics")),
        )
        .unwrap()
        .expect("lyrics row");

        assert_eq!(row.format, LyricsFormat::Plain);
        assert_eq!(row.source, LyricsSource::Embedded);
        assert_eq!(row.raw_text, "plain embedded lyrics");
        fs::remove_dir_all(&temp_dir).ok();
    }

    #[test]
    fn lyrics_scrape_candidate_writes_unsupported_sentinel_when_all_candidates_decode_fail() {
        let temp_dir = std::env::temp_dir().join(format!("lianyin-lyrics-sentinel-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&temp_dir).unwrap();
        let audio_path = temp_dir.join("song.flac");
        fs::write(&audio_path, b"not-audio").unwrap();
        fs::write(temp_dir.join("song.lrc"), [0xff, 0xfe]).unwrap();
        fs::write(temp_dir.join("song.vtt"), [0xff, 0xfe]).unwrap();

        let row = super::build_music_lyrics_row_for_path(MusicId::new(), &audio_path, None)
            .unwrap()
            .expect("lyrics row");

        assert_eq!(row.status(), LyricsStatus::Unsupported);
        assert_eq!(row.parse_status, LyricsParseStatus::DecodeFailed);
        assert!(row.raw_text.is_empty());
        assert!(!row.content_hash.is_empty());
        fs::remove_dir_all(&temp_dir).ok();
    }
}
