use super::CueAlbum;
use flac_codec::{
    decode::FlacSampleReader,
    encode::{FlacSampleWriter, Options},
    metadata::VorbisComment,
};

// Both cuts are off FLAC block boundaries. Preserve leading and inter-track audio.
#[test]
fn cue_import_preserves_pcm_and_replaces_track_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let pcm = (0..23_410)
        .map(|i| (i * 619) % 13_000_000 - 6_500_000)
        .collect::<Vec<_>>();
    let image = tmp.path().join("Album.flac");
    let mut writer = FlacSampleWriter::create(
        &image,
        Options::default()
            .tag("TITLE", "Whole CD")
            .tag("GENRE", "Test")
            .tag("CUESHEET", "image"),
        44_100,
        24,
        2,
        Some(pcm.len() as u64),
    )
    .unwrap();
    writer.write(&pcm).unwrap();
    writer.finalize().unwrap();
    let path = tmp.path().join("Album.cue");
    let cue = r#"TITLE "Album"
PERFORMER "Various"
FILE ".\Album.flac" WAVE
  TRACK 01 AUDIO
    TITLE "One"
    INDEX 01 00:00:01
  TRACK 02 AUDIO
    TITLE "Two"
    PERFORMER "Second"
    INDEX 00 00:00:08
    INDEX 01 00:00:09
"#;
    std::fs::write(&path, cue).unwrap();
    let album = CueAlbum::open(&path).unwrap();
    album.write_tracks(tmp.path(), || false).unwrap();
    let mut joined = Vec::new();
    for (name, title, artist) in [("01.flac", "One", "Various"), ("02.flac", "Two", "Second")] {
        let mut reader = FlacSampleReader::open(tmp.path().join(name)).unwrap();
        let tags = reader.metadata().get::<VorbisComment>().unwrap();
        for (key, value) in [
            ("TITLE", title),
            ("ARTIST", artist),
            ("ALBUM", "Album"),
            ("GENRE", "Test"),
        ] {
            assert_eq!(tags.get(key), Some(value));
        }
        assert_eq!(tags.get("CUESHEET"), None);
        assert_eq!(u32::from(reader.metadata().streaminfo().bits_per_sample), 24);
        reader.read_to_end(&mut joined).unwrap();
        if name == "01.flac" {
            assert_eq!(joined.len(), 9 * 588 * 2);
        }
    }
    assert_eq!(joined, pcm);
    std::fs::write(&path, cue.replace("00:00:09", "00:00:01")).unwrap();
    assert!(CueAlbum::open(&path).is_err());
}
