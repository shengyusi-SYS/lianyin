//! Host settings are read on profile/setting changes, never in a device callback.
//! A playback keeps its first decision. Publication can only downgrade that target.
use std::path::PathBuf;

use lianyin_share::structs::{library::Library, resource::ResourceRetention};
use lianyin_share::structs::{library::LibraryRetention, settings::AudioRetention};

use crate::db::{AppDb, RootRetention};

#[derive(Debug, Clone)]
pub(crate) struct MainLibrary {
    pub(crate) id: String,
    pub(crate) path: PathBuf,
}

impl MainLibrary {
    pub(crate) fn current(db: &AppDb) -> anyhow::Result<Option<Self>> {
        Ok(db.find_default_library()?.and_then(Self::active))
    }

    /// A long write must still publish to the root selected when it began.
    pub(crate) fn accepts(db: &AppDb, id: &str, path: &std::path::Path) -> anyhow::Result<bool> {
        use lianyin_share::structs::invoke::ParentFilter;
        Ok(db
            .get_list_library(Some(vec![id.to_owned()]), &ParentFilter::Any)?
            .into_iter()
            .filter_map(Self::active)
            .any(|root| root.path == path && root.path.is_dir()))
    }

    fn active(library: Library) -> Option<Self> {
        (library.private.is_default
            && library.private.enabled
            && library.private.source.is_none()
            && library.private.external.is_none())
        .then(|| Self {
            id: library.meta.id,
            path: library.meta.path.into(),
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RetentionPolicy {
    pub(crate) target: Option<MainLibrary>,
    pub(crate) skip_lossy_upscales: bool,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            target: None,
            skip_lossy_upscales: true,
        }
    }
}

/// An immutable snapshot for both preparation and first presentation.
/// Only changes to roots or preferences read the stores.
pub(super) struct HostRetention {
    pub(super) network: LibraryRetention,
    pub(super) roots: std::collections::HashMap<String, RootRetention>,
    pub(super) saving: RetentionPolicy,
}

impl Default for HostRetention {
    fn default() -> Self {
        Self {
            network: LibraryRetention {
                inherited: AudioRetention::Direct,
                ..Default::default()
            },
            roots: Default::default(),
            saving: Default::default(),
        }
    }
}

impl HostRetention {
    pub(super) fn read(db: &AppDb) -> anyhow::Result<Self> {
        let settings = db.get_backend_settings()?;
        let main = db.find_default_library()?;
        let main_shared = main.as_ref().is_some_and(|lib| lib.private.shared);
        Ok(Self {
            network: LibraryRetention {
                inherited: settings.audio_retention,
                selected: None,
                main_shared,
            },
            roots: db.retention_roots()?,
            saving: RetentionPolicy {
                target: main.and_then(MainLibrary::active),
                skip_lossy_upscales: settings.skip_lossy_upscales,
            },
        })
    }

    pub(super) fn library(&self, root: Option<&str>) -> LibraryRetention {
        let mut policy = self.network;
        if let Some(root) = root.and_then(|id| self.roots.get(id)) {
            policy.selected = root.selected;
            if root.local {
                policy.inherited = AudioRetention::Direct;
            }
        }
        policy
    }

    pub(super) fn decision(&self, root: Option<&str>) -> Option<RetentionPolicy> {
        match self.library(root).effective() {
            AudioRetention::Direct => None,
            AudioRetention::Cache => Some(RetentionPolicy {
                target: None,
                skip_lossy_upscales: self.saving.skip_lossy_upscales,
            }),
            AudioRetention::Save => Some(self.saving.clone()),
        }
    }
}

impl RetentionPolicy {
    pub(super) fn destination(&self, db: &AppDb) -> (Option<String>, PathBuf, ResourceRetention) {
        match &self.target {
            Some(target) => (
                Some(target.id.clone()),
                target.path.clone(),
                ResourceRetention::Solidified,
            ),
            None => (None, db.audio_cache_dir().to_owned(), ResourceRetention::Cache),
        }
    }
}
