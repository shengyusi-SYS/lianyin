//! A single, local FLAC image and its external CUE. The library owns publication;
//! this module only validates the sheet and writes tracks into a staging directory.
use std::{
    fs::{self, File},
    io::BufReader,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use cuna::CueSheet;
use flac_codec::{
    decode::FlacSampleReader,
    encode::{FlacSampleWriter, Options},
    metadata::{BlockList, Picture, VorbisComment},
};
use lianyin_share::structs::resource::ResourceFileVersion;

use crate::file_identity::resource_file_version;

pub struct CueAlbum {
    source: PathBuf,
    version: ResourceFileVersion,
    reader: FlacSampleReader<BufReader<File>>,
    directory: String,
    tracks: Vec<Track>,
}

struct Track {
    file_name: String,
    end_frame: u64,
    tags: VorbisComment,
}

impl CueAlbum {
    pub fn open(path: &Path) -> Result<Self> {
        ensure!(extension_is(path, "cue"), "Select a CUE sheet");
        let bytes = fs::read(path)?;
        let text = std::str::from_utf8(&bytes)
            .map(std::borrow::Cow::Borrowed)
            .or_else(|_| {
                let encoding = encoding_rs::Encoding::for_bom(&bytes).map_or(encoding_rs::GB18030, |(enc, _)| enc);
                let (text, _, malformed) = encoding.decode(&bytes);
                ensure!(!malformed, "Invalid CUE text encoding");
                Ok::<_, anyhow::Error>(text)
            })?;
        let sheet = CueSheet::new(cuna::trim_utf8_header(&text))?;
        let [disc] = sheet.files.as_slice() else {
            anyhow::bail!("Expected one FILE in the CUE sheet")
        };
        // Rippers on Windows also emit ".\\" when the sheet and the image are siblings.
        let name = disc
            .name
            .strip_prefix("./")
            .or_else(|| disc.name.strip_prefix(".\\"))
            .unwrap_or(&disc.name);
        let name = Path::new(name);
        ensure!(
            name.file_name() == Some(name.as_os_str()) && extension_is(name, "flac"),
            "Expected a FLAC file in the CUE directory"
        );
        let source = path.with_file_name(name);
        let file = File::open(&source).context("Cannot open CUE audio file")?;
        let version = resource_file_version(&file.metadata()?)?;
        let reader = FlacSampleReader::new(BufReader::new(file))?;
        let tracks = track_plan(&sheet, &disc.tracks, reader.metadata())?;

        // Reuse a completed import without hashing the whole album again.
        let mut key = blake3::Hasher::new();
        key.update(&bytes);
        key.update(&reader.metadata().streaminfo().md5.unwrap_or_default());
        key.update(&version.size.to_le_bytes());
        key.update(&version.modified_ns.unwrap_or_default().to_le_bytes());
        let stem: String = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .chars()
            .take(44)
            .collect();
        let directory = format!("CUE - {stem} - {}", &key.finalize().to_hex()[..16]);
        Ok(Self {
            source,
            version,
            reader,
            directory,
            tracks,
        })
    }

    pub fn directory(&self) -> &str {
        &self.directory
    }

    pub fn files(&self) -> impl ExactSizeIterator<Item = &str> {
        self.tracks.iter().map(|t| t.file_name.as_str())
    }

    /// Preserve interleaved integers exactly. Split even in the middle of an
    /// encoded frame, with only one input and one output block in flight.
    pub fn write_tracks(mut self, staging: &Path, cancelled: impl Fn() -> bool) -> Result<()> {
        let info = self.reader.metadata().streaminfo().clone();
        let channels = info.channels.get();
        let mut start = 0;
        for track in self.tracks {
            let options = self.reader.metadata().get_all::<Picture>().fold(
                Options::default().fast_channel_correlation(true).comment(track.tags),
                |opts, picture| opts.picture(picture.clone()),
            );
            let mut left = (track.end_frame - start) * u64::from(channels);
            let mut writer = FlacSampleWriter::create(
                staging.join(track.file_name),
                options,
                info.sample_rate,
                info.bits_per_sample.into(),
                channels,
                Some(left),
            )?;
            while left > 0 {
                ensure!(!cancelled(), "CUE import cancelled");
                let buf = self.reader.fill_buf()?;
                ensure!(!buf.is_empty(), "Truncated FLAC image");
                let n = left.min(buf.len() as u64) as usize;
                writer.write(&buf[..n])?;
                self.reader.consume(n);
                left -= n as u64;
            }
            writer.finalize()?;
            start = track.end_frame;
        }
        ensure!(self.reader.fill_buf()?.is_empty(), "FLAC length changed");
        ensure!(
            resource_file_version(&fs::metadata(self.source)?)? == self.version,
            "FLAC changed during import"
        );
        Ok(())
    }
}

fn extension_is(path: &Path, ext: &str) -> bool {
    path.extension().is_some_and(|s| s.eq_ignore_ascii_case(ext))
}

fn track_plan(sheet: &CueSheet, tracks: &[cuna::track::Track], metadata: &BlockList) -> Result<Vec<Track>> {
    let info = metadata.streaminfo();
    let total = info.total_samples.context("Unknown FLAC length")?.get();
    let mut album = metadata.get::<VorbisComment>().cloned().unwrap_or_default();
    // Album credits and artwork carry over. A recording identity, duration or
    // track gain for the entire image would describe the wrong recording.
    for key in [
        "CUESHEET",
        "TITLE",
        "TRACKNUMBER",
        "TRACKTOTAL",
        "TOTALTRACKS",
        "ISRC",
        "LYRICS",
        "MUSICBRAINZ_TRACKID",
        "MUSICBRAINZ_RELEASETRACKID",
        "REPLAYGAIN_TRACK_GAIN",
        "REPLAYGAIN_TRACK_PEAK",
    ] {
        album.remove(key);
    }
    if !sheet.title().is_empty() {
        album.replace("ALBUM", sheet.title());
    }
    if !sheet.performer().is_empty() {
        album.replace("ALBUMARTIST", sheet.performer());
        album.replace("ARTIST", sheet.performer());
    }

    ensure!(!tracks.is_empty(), "No audio tracks in CUE");
    album.insert("TRACKTOTAL", tracks.len());
    let mut plan: Vec<Track> = Vec::with_capacity(tracks.len());
    let mut previous = None;
    for track in tracks {
        ensure!(track.format.eq_ignore_ascii_case("AUDIO"), "Non-audio CUE track");
        let mut indices = track.index.iter().filter(|index| index.id() == 1);
        let index = indices.next().context("Missing INDEX 01")?;
        let frame = u64::from(index.begin_time.total_frames()) * u64::from(info.sample_rate) / 75;
        ensure!(
            indices.next().is_none()
                && frame < total
                && previous.is_none_or(|(id, prev)| track.id() > id && frame > prev),
            "Invalid CUE track sequence or boundary"
        );
        // INDEX 00 belongs to the preceding track, and the first track
        // retains any audio before its INDEX 01.
        if let Some(prev) = plan.last_mut() {
            prev.end_frame = frame;
        }
        previous = Some((track.id(), frame));
        let mut tags = album.clone();
        tags.insert("TRACKNUMBER", track.id());
        if !track.title.is_empty() {
            tags.replace("TITLE", &track.title);
        }
        if !track.performer.is_empty() {
            tags.replace("ARTIST", &track.performer);
        }
        if let Some(code) = &track.isrc {
            tags.insert("ISRC", code);
        }
        plan.push(Track {
            file_name: format!("{:02}.flac", track.id()),
            end_frame: total,
            tags,
        });
    }
    Ok(plan)
}

#[cfg(test)]
#[path = "cue_tests.rs"]
mod tests;
