//! Tag-only readers for collections outside Symphonia's demuxers.
//! Map into the same revisions as ordinary files so artwork, credits, lyrics
//! and catalog identity follow the same rules regardless of container.
use std::io::{Read, Seek};

use anyhow::{Result, ensure};
use lofty::{
    ape::ApeFile,
    config::ParseOptions,
    file::{AudioFile, TaggedFile, TaggedFileExt},
    tag::{ItemKey, TagType},
    wavpack::WavPackFile,
};
use symphonia::core::meta::{MetadataBuilder, MetadataRevision, StandardTagKey as Key, Tag, Value, Visual};

pub(super) struct CollectionMetadata {
    pub codec: &'static str,
    pub rate: u32,
    pub bits: u32,
    pub duration_ms: u32,
    pub tags: MetadataRevision,
}

fn ape(stream: &mut (impl Read + Seek), options: ParseOptions) -> Result<ApeFile> {
    let file = ApeFile::read_from(stream, options)?;
    ensure!(
        file.properties().version() >= 3950,
        "Unsupported Monkey's Audio version"
    );
    Ok(file)
}

fn properties_only() -> ParseOptions {
    ParseOptions::new().read_tags(false).read_cover_art(false)
}

pub(super) fn validate_ape(stream: &mut (impl Read + Seek)) -> Result<()> {
    ape(stream, properties_only()).map(drop)
}

pub(super) fn validate_wavpack(stream: &mut (impl Read + Seek)) -> Result<()> {
    wavpack(stream, properties_only()).map(drop)
}

fn wavpack(stream: &mut (impl Read + Seek), options: ParseOptions) -> Result<WavPackFile> {
    let file = WavPackFile::read_from(stream, options)?;
    ensure!(
        file.properties().is_lossless(),
        "Only lossless PCM WavPack is supported"
    );
    Ok(file)
}

impl super::FileFormat {
    /// A channel count alone cannot describe multichannel ordering.
    pub fn from_wavpack(stream: &mut (impl Read + Seek)) -> Result<Option<(Self, u64)>> {
        let file = wavpack(stream, properties_only())?;
        let props = file.properties();
        if props.sample_rate() < 50 || !matches!(props.channels(), 1 | 2) {
            return Ok(None);
        }
        Ok(Some((
            Self {
                rate_hz: props.sample_rate(),
                channels: props.channels(),
                layout: None,
                source_bits: Some(props.bit_depth().into()),
            },
            props.duration().as_millis() as u64,
        )))
    }
}

pub(super) fn read_ape(stream: &mut (impl Read + Seek), cover: bool) -> Result<CollectionMetadata> {
    let file = ape(stream, ParseOptions::new().read_cover_art(cover))?;
    Ok(metadata(file.into(), "ape"))
}

pub(super) fn read_wavpack(stream: &mut (impl Read + Seek), cover: bool) -> Result<CollectionMetadata> {
    let file = wavpack(stream, ParseOptions::new().read_cover_art(cover))?;
    Ok(metadata(file.into(), "wavpack"))
}

fn metadata(mut file: TaggedFile, codec: &'static str) -> CollectionMetadata {
    let tag = file
        .remove(file.primary_tag_type())
        .or_else(|| file.remove(TagType::Id3v2))
        .or_else(|| file.remove(TagType::Id3v1));
    let props = file.properties();
    CollectionMetadata {
        codec,
        rate: props.sample_rate().unwrap_or_default(),
        bits: u32::from(props.bit_depth().unwrap_or_default()),
        duration_ms: props.duration().as_millis().try_into().unwrap_or_default(),
        tags: revision(tag),
    }
}

fn revision(tag: Option<lofty::tag::Tag>) -> MetadataRevision {
    let mut metadata = MetadataBuilder::new();
    let Some(mut tag) = tag else { return metadata.metadata() };
    for item in tag.items() {
        let Some(value) = item.value().text() else { continue };
        let key = item.key();
        let standard = match key {
            ItemKey::TrackTitle => Key::TrackTitle,
            ItemKey::TrackArtist => Key::Artist,
            ItemKey::AlbumTitle => Key::Album,
            ItemKey::AlbumArtist => Key::AlbumArtist,
            ItemKey::AlbumArtistSortOrder => Key::SortAlbumArtist,
            ItemKey::TrackArtistSortOrder => Key::SortArtist,
            ItemKey::TrackNumber => Key::TrackNumber,
            ItemKey::TrackTotal => Key::TrackTotal,
            ItemKey::DiscNumber => Key::DiscNumber,
            ItemKey::DiscTotal => Key::DiscTotal,
            ItemKey::Lyrics | ItemKey::UnsyncLyrics => Key::Lyrics,
            ItemKey::Genre => Key::Genre,
            ItemKey::Language => Key::Language,
            ItemKey::Composer => Key::Composer,
            ItemKey::Lyricist => Key::Lyricist,
            ItemKey::Comment => Key::Comment,
            ItemKey::Year | ItemKey::RecordingDate | ItemKey::ReleaseDate => Key::Date,
            ItemKey::OriginalReleaseDate => Key::OriginalDate,
            ItemKey::MusicBrainzArtistId => Key::MusicBrainzArtistId,
            ItemKey::MusicBrainzReleaseId => Key::MusicBrainzAlbumId,
            ItemKey::MusicBrainzRecordingId => Key::MusicBrainzTrackId,
            ItemKey::MusicBrainzReleaseGroupId => Key::MusicBrainzReleaseGroupId,
            ItemKey::MusicBrainzTrackId => Key::MusicBrainzReleaseTrackId,
            _ => continue,
        };
        metadata.add_tag(Tag::new(
            Some(standard),
            key.map_key(tag.tag_type()).unwrap_or_default(),
            Value::String(value.into()),
        ));
    }
    if !tag.pictures().is_empty() {
        let index = tag
            .pictures()
            .iter()
            .position(|picture| picture.pic_type() == lofty::picture::PictureType::CoverFront)
            .unwrap_or(0);
        let picture = tag.remove_picture(index);
        metadata.add_visual(Visual {
            media_type: picture.mime_type().map(ToString::to_string).unwrap_or_default(),
            dimensions: None,
            bits_per_pixel: None,
            color_mode: None,
            usage: None,
            tags: Vec::new(),
            data: picture.into_data().into_boxed_slice(),
        });
    }
    metadata.metadata()
}
