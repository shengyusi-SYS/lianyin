//! Rank a known batch. Remotes are looked up only after these paths fail.
use super::SourceInput;
use lianyin_share::structs::player_state::ZoneSourcePreference;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Location {
    HostSaved,
    HostCache,
    HostFile,
    SubmitterFile,
    HostExternal,
    SubmitterExternal,
    Original,
    Other,
}

impl Location {
    pub(super) fn of_file(origin: &crate::db::FileOrigin) -> Self {
        if origin.independent() {
            Self::HostSaved
        } else if origin.retention == Some(lianyin_share::structs::resource::ResourceRetention::Cache) {
            Self::HostCache
        } else if origin.network_mount {
            Self::HostExternal
        } else {
            Self::HostFile
        }
    }
}

#[derive(Debug, Default, Clone)]
pub(super) struct Quality {
    pub codec: String,
    pub bits: u32,
    pub rate: u32,
    pub bitrate: u32,
    pub upscaled: bool,
}

#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub input: SourceInput,
    pub location: Location,
    pub quality: Quality,
    pub original: bool,
    /// Unknown representations require local admission after a successful HEAD.
    #[cfg(not(feature = "local-preview"))]
    pub discovered: Option<Box<lianyin_share::structs::request::ResourceTrackCandidate>>,
}

impl Quality {
    pub(super) fn of(file: &crate::db::PlaybackFile) -> Self {
        Self::from_basis(
            &file.basis,
            file.derivation.lossy_source == Some(true) || file.derivation.upscaled == Some(true),
        )
    }

    pub fn from_basis(basis: &lianyin_share::structs::resource::ResourceSourceBasis, upscaled: bool) -> Self {
        let codec = if basis.codec.is_empty() {
            &basis.format
        } else {
            &basis.codec
        };
        Self {
            codec: codec.to_ascii_lowercase(),
            bits: basis.bits_per_sample,
            rate: basis.sample_rate,
            bitrate: basis.bitrate,
            upscaled,
        }
    }

    fn lossless(&self) -> bool {
        !self.upscaled
            && (matches!(
                self.codec.as_str(),
                "flac" | "alac" | "ape" | "wavpack" | "dsd" | "tta" | "pcm"
            ) || (self.codec.starts_with("pcm_") && !matches!(self.codec.as_str(), "pcm_alaw" | "pcm_mulaw")))
    }
    fn specs(&self) -> Option<(u32, u32)> {
        if self.lossless() {
            (self.bits > 0 && self.rate > 0).then_some((self.bits, self.rate))
        } else if self.bitrate > 0
            && matches!(
                self.codec.as_str(),
                "mp3" | "aac" | "opus" | "vorbis" | "mp2" | "mp1" | "speex"
            )
        {
            Some((self.bitrate, 0))
        } else {
            None
        }
    }
}

/// Apply batch filters anew for each attempt. A lower-rate copy can be
/// eligible again when the last better copy of that codec is gone.
pub(super) fn take_next(paths: &mut Vec<Candidate>, preference: ZoneSourcePreference) -> Option<Candidate> {
    if paths.len() < 2 {
        return paths.pop();
    }
    let held = |p: &Candidate| {
        matches!(
            p.location,
            Location::HostSaved | Location::HostCache | Location::HostFile
        )
    };
    let only_local = preference == ZoneSourcePreference::HostLocalFirst && paths.iter().any(held);
    let allowed = |p: &Candidate| !only_local || held(p);
    let lossless = paths.iter().any(|p| allowed(p) && p.quality.lossless());
    let eligible = || {
        paths
            .iter()
            .enumerate()
            .filter(|(_, p)| allowed(p) && (!lossless || p.quality.lossless()))
    };
    let mut highest = std::collections::HashMap::new();
    for (_, p) in eligible() {
        if let Some(specs) = p.quality.specs() {
            let best = highest.entry(p.quality.codec.as_str()).or_insert(specs);
            *best = (*best).max(specs);
        }
    }
    let index = eligible()
        .filter(|(_, p)| {
            p.quality
                .specs()
                .is_none_or(|s| highest.get(p.quality.codec.as_str()) == Some(&s))
        })
        .min_by_key(|(_, p)| (p.location, !p.original, &p.input))?
        .0;
    Some(paths.swap_remove(index))
}

#[cfg(test)]
mod tests {
    use super::super::SourceInput;
    use super::{Candidate, Location::*, Quality, ZoneSourcePreference::*, take_next};
    use lianyin_share::structs::resource::ResourceLocator;

    #[test]
    fn zone_selection_reconsiders_each_codec_group_after_a_path_fails() {
        let path = |location, codec: &str, bitrate| Candidate {
            #[cfg(not(feature = "local-preview"))]
            discovered: None,
            location,
            original: location == HostFile,
            input: SourceInput {
                read_music_id: None,
                locator: ResourceLocator::LocalFile {
                    path: format!("{location:?}"),
                },
                resource: Default::default(),
                external_revision: None,
            },
            quality: Quality::from_basis(
                &lianyin_share::structs::resource::ResourceSourceBasis {
                    codec: codec.into(),
                    bitrate,
                    ..Default::default()
                },
                false,
            ),
        };
        let a = path(HostFile, "mp3", 128);
        let mut mp3 = path(HostExternal, "mp3", 320);
        mp3.original = true;
        let cache = path(HostCache, "mp3", 128);
        let saved = path(HostSaved, "mp3", 128);
        let mut mounted = vec![mp3, a.clone(), cache, saved];
        assert_eq!(
            take_next(&mut mounted.clone(), QualityFirst).unwrap().location,
            HostExternal
        );
        assert_eq!(take_next(&mut mounted, HostLocalFirst).unwrap().location, HostSaved);
        assert_eq!(take_next(&mut mounted, HostLocalFirst).unwrap().location, HostCache);
        let b = path(SubmitterFile, "opus", 128);
        let c = path(Original, "mp3", 320);
        for batch in [[&a, &b, &c], [&c, &b, &a], [&b, &a, &c]] {
            let mut paths = batch.map(Clone::clone).to_vec();
            assert_eq!(
                take_next(&mut paths.clone(), HostLocalFirst).unwrap().location,
                HostFile
            );
            for location in [SubmitterFile, Original, HostFile] {
                assert_eq!(take_next(&mut paths, QualityFirst).unwrap().location, location);
            }
        }
    }
}
