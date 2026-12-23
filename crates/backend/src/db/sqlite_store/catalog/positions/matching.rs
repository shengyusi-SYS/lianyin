use lianyin_share::structs::{music::CatalogIdentifierKind, resource::ResourceSourceBasis};
use std::collections::BTreeMap;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

/// Candidate keys are only for lookup. Always check the original pair before grouping.
pub(in crate::db::sqlite_store::catalog) struct Evidence {
    track_key: Option<String>,
    tags_key: Option<String>,
    release: Option<String>,
    scoped_releases: BTreeMap<String, String>,
    recording: Option<String>,
    contradictory: bool,
    pub(super) tags: [String; 4],
    edition: String,
    dates: [String; 2],
    isrc: String,
    disc: u32,
    track: u32,
    disc_total: Option<u32>,
    track_total: Option<u32>,
    duration_ms: u32,
    second_precision: bool,
}

pub(in crate::db::sqlite_store::catalog) fn normalize(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .nfc()
        .collect()
}

fn conflicts<T: PartialEq>(a: &Option<T>, b: &Option<T>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a != b)
}

fn known_difference(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && a != b
}

fn dates_conflict(a: &str, b: &str) -> bool {
    // A year-only observation can agree with a more precise date.
    known_difference(a, b) && a.split('-').zip(b.split('-')).any(|(a, b)| a != b)
}

impl Evidence {
    pub(in crate::db::sqlite_store::catalog) fn new(basis: &ResourceSourceBasis) -> Self {
        let mut track_key = None;
        let mut release = None;
        let mut recording = None;
        let mut scoped_releases = BTreeMap::new();
        let mut contradictory = false;
        // Only MusicBrainz has a global namespace in this catalog.
        for id in &basis.identifiers {
            if id.kind == CatalogIdentifierKind::Release
                && (id.authority.starts_with("external:") || id.authority == "source")
                && !id.value.is_empty()
            {
                contradictory |= scoped_releases
                    .insert(id.authority.clone(), id.value.clone())
                    .is_some_and(|previous| previous != id.value);
            }
            if !id.authority.trim().eq_ignore_ascii_case("musicbrainz") {
                continue;
            }
            let Ok(uuid) = Uuid::parse_str(id.value.trim()) else {
                continue;
            };
            if uuid.is_nil() {
                continue;
            }
            let slot = match id.kind {
                CatalogIdentifierKind::ReleaseTrack => &mut track_key,
                CatalogIdentifierKind::Release => &mut release,
                CatalogIdentifierKind::Recording => &mut recording,
                _ => continue,
            };
            let value = uuid.to_string();
            contradictory |= slot.as_ref().is_some_and(|old| old != &value);
            *slot = Some(value);
        }

        let tags = [&basis.title, &basis.artist, &basis.album, &basis.album_artist].map(|value| normalize(value));
        let edition = normalize(&basis.edition);
        // The actual slot is useful even when its denominator is broken.
        // Never use that denominator to infer a missing number.
        let disc_total = basis.disc_total.filter(|&n| n > 0 && n >= basis.disc_number);
        let track_total = basis.track_total.filter(|&n| n > 0 && n >= basis.track_number);
        let disc = match (basis.disc_number, disc_total) {
            (0, Some(1)) => 1,
            (number, _) => number,
        };
        let track = basis.track_number;
        let tags_key = (tags.iter().all(|tag| !tag.is_empty()) && disc > 0 && track > 0 && basis.duration_ms > 0)
            .then(|| serde_json::to_string(&(disc, track, &tags, &edition)).expect("plain track tags"));
        Self {
            track_key,
            tags_key,
            release,
            scoped_releases,
            recording,
            contradictory,
            tags,
            edition,
            dates: [normalize(&basis.release_date), normalize(&basis.original_date)],
            isrc: basis.isrc.replace(['-', ' '], "").to_ascii_uppercase(),
            disc,
            track,
            disc_total,
            track_total,
            duration_ms: basis.duration_ms,
            second_precision: basis.second_precision,
        }
    }

    pub(super) fn track_key(&self) -> Option<&str> {
        self.track_key.as_deref()
    }

    pub(super) fn tags_key(&self) -> Option<&str> {
        self.tags_key.as_deref()
    }

    /// Compare releases independently from their projected object ids.
    /// Only a shared slot can contradict the recording on the other side.
    pub(in crate::db::sqlite_store::catalog) fn consistent_release(&self, other: &Self) -> bool {
        let same_disc = self.disc != 0 && self.disc == other.disc;
        let same_slot = same_disc && self.track != 0 && self.track == other.track;
        !self.contradictory
            && !other.contradictory
            && !conflicts(&self.release, &other.release)
            && !conflicts(&self.disc_total, &other.disc_total)
            && !(same_disc && conflicts(&self.track_total, &other.track_total))
            && !known_difference(&self.tags[2], &other.tags[2])
            && !known_difference(&self.tags[3], &other.tags[3])
            && !known_difference(&self.edition, &other.edition)
            && !dates_conflict(&self.dates[0], &other.dates[0])
            && (!same_slot || self.compatible(other, false))
    }

    pub(super) fn compatible(&self, other: &Self, same_publisher: bool) -> bool {
        if self.contradictory
            || other.contradictory
            || conflicts(&self.track_key, &other.track_key)
            || conflicts(&self.recording, &other.recording)
            || conflicts(&self.release, &other.release)
            || (same_publisher
                && self
                    .scoped_releases
                    .iter()
                    .any(|(scope, id)| other.scoped_releases.get(scope).is_some_and(|other| id != other)))
            || conflicts(&self.disc_total, &other.disc_total)
            || conflicts(&self.track_total, &other.track_total)
            || (self.disc != 0 && other.disc != 0 && self.disc != other.disc)
            || (self.track != 0 && other.track != 0 && self.track != other.track)
            || known_difference(&self.isrc, &other.isrc)
            || known_difference(&self.edition, &other.edition)
            || self.tags.iter().zip(&other.tags).any(|(a, b)| known_difference(a, b))
            || self.dates.iter().zip(&other.dates).any(|(a, b)| dates_conflict(a, b))
        {
            return false;
        }

        // Allow encoder padding, or a truncated second from a coarse provider.
        let tolerance_ms = if self.second_precision || other.second_precision {
            999
        } else {
            250
        };
        self.duration_ms == 0 || other.duration_ms == 0 || self.duration_ms.abs_diff(other.duration_ms) <= tolerance_ms
    }
}
