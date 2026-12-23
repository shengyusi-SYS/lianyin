//! Acquisition receipts retain source observations separately from adopted catalog metadata.
use anyhow::Result;
use lianyin_share::structs::{
    music::MusicId,
    resource::{
        FileContentKey, FileDerivation, ResourceContentConfirmation, ResourceInstanceId, ResourceObservation,
        ResourceReadConstraint, ResourceSourceBasis,
    },
};
use serde::{Deserialize, Serialize};

use super::{AcquiredMusicResourceInput, AppDb};

/// Raw root choices. A change to the network default must not rewrite roots.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RootRetention {
    pub local: bool,
    pub selected: Option<lianyin_share::structs::settings::AudioRetention>,
}

/// Read only the technical fields of an existing ResourceSourceBasis.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct FileAudio {
    pub codec: String,
    pub bits_per_sample: u32,
    pub sample_rate: u32,
}

/// Per-instance playback facts, local to this controller. Never sent to peers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FileOrigin {
    pub root: Option<String>,
    pub network_mount: bool,
    pub main_library: bool,
    pub retention: Option<lianyin_share::structs::resource::ResourceRetention>,
    pub audio: Option<FileAudio>,
}

impl FileOrigin {
    pub(crate) fn independent(&self) -> bool {
        use lianyin_share::structs::resource::ResourceRetention;
        self.main_library
            || matches!(
                self.retention,
                Some(ResourceRetention::Downloaded | ResourceRetention::Solidified)
            )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AcquiredFileFacts {
    /// Local policy reference only. Never transferred as catalog evidence.
    #[serde(default)]
    pub origin_root: Option<String>,
    pub derivation: FileDerivation,
    pub basis: Option<ResourceSourceBasis>,
    /// First acquisition only. Replay evaluates the current policy instead.
    pub filtered_on_acquisition: Option<bool>,
}

/// Reusing bytes for an acquisition and explicitly adding one original entry
/// have different proofs. Only the latter uses an open detail selection.
pub(crate) enum CopyPurpose<'a> {
    Acquisition {
        destination: lianyin_share::structs::resource::ResourceRetention,
        facts: &'a AcquiredFileFacts,
        promoting: Option<ResourceObservation>,
    },
    AddOriginal(Option<&'a lianyin_share::structs::invoke::CatalogPositionSelection>),
}

impl AppDb {
    pub(crate) fn playback_file_origins(
        &self,
        instances: &[ResourceInstanceId],
    ) -> Result<std::collections::HashMap<ResourceInstanceId, FileOrigin>> {
        self.sqlite.playback_file_origins(instances)
    }

    pub(crate) fn acquisition_source(
        &self,
        music_id: &MusicId,
        peer: Option<(&str, &MusicId)>,
        selected: &ResourceReadConstraint,
    ) -> Result<(MusicId, AcquiredFileFacts)> {
        self.sqlite.acquisition_source(music_id, peer, selected)
    }

    pub(crate) fn file_derivation(&self, key: &FileContentKey) -> Result<FileDerivation> {
        self.sqlite.file_derivation(key)
    }

    pub(crate) fn acquired_file_facts(
        &self,
        instance_id: ResourceInstanceId,
        key: &FileContentKey,
    ) -> Result<Vec<(MusicId, AcquiredFileFacts)>> {
        self.sqlite.acquired_file_facts(instance_id, key)
    }

    pub(crate) fn register_acquired_music_resource_with_facts(
        &self,
        input: &AcquiredMusicResourceInput,
        facts: &AcquiredFileFacts,
        promoting: Option<ResourceObservation>,
    ) -> Result<ResourceContentConfirmation> {
        self.sqlite
            .register_acquired_music_resource_with_facts(input, facts, promoting)
    }

    pub(crate) fn adopt_readable_resource_with_facts(
        &self,
        music_id: &MusicId,
        observation: ResourceObservation,
        key: &FileContentKey,
        purpose: CopyPurpose<'_>,
    ) -> Result<ResourceContentConfirmation> {
        self.sqlite
            .adopt_readable_resource_with_facts(music_id, observation, key, purpose)
    }
}
