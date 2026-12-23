//! Private connections and root scopes share the existing atomic JSON owner.
use super::{ExternalSourceConfig, base_url, webdav};
use anyhow::{Context, Result, ensure};
use lianyin_share::structs::external_source::{
    ExternalLibraryScope, ExternalSourceConnection, ExternalSourceKind, ExternalSourceSummary,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ExternalSourceProfile {
    pub name: String,
    pub connection: ExternalSourceConnection,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExternalLibraryBinding {
    pub source_id: String,
    pub scope: ExternalLibraryScope,
    pub auto_update: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(from = "ExternalConfigFile")]
pub(crate) struct ExternalSourceStore {
    pub connections: HashMap<String, ExternalSourceProfile>,
    pub libraries: HashMap<String, ExternalLibraryBinding>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ExternalConfigFile {
    Current {
        connections: HashMap<String, ExternalSourceProfile>,
        libraries: HashMap<String, ExternalLibraryBinding>,
    },
    Legacy(HashMap<String, ExternalSourceConfig>),
}

impl From<ExternalConfigFile> for ExternalSourceStore {
    fn from(file: ExternalConfigFile) -> Self {
        match file {
            ExternalConfigFile::Current { connections, libraries } => Self { connections, libraries },
            ExternalConfigFile::Legacy(roots) => {
                let mut store = Self::default();
                for (id, mut config) in roots {
                    let scope = match config.connection.kind {
                        ExternalSourceKind::WebDav => {
                            let path = base_url(&config.connection)
                                .map(|url| url.path().to_owned())
                                .unwrap_or_default();
                            ExternalLibraryScope::WebDav { path }
                        }
                        ExternalSourceKind::Navidrome => ExternalLibraryScope::Navidrome {
                            music_folder_id: config.connection.music_folder_id.take(),
                        },
                    };
                    store.libraries.insert(
                        id.clone(),
                        ExternalLibraryBinding {
                            source_id: id.clone(),
                            scope,
                            auto_update: config.auto_update,
                        },
                    );
                    store.connections.insert(
                        id,
                        ExternalSourceProfile {
                            name: String::new(),
                            connection: config.connection,
                        },
                    );
                }
                store
            }
        }
    }
}

impl ExternalSourceProfile {
    pub(crate) fn summary(&self, id: &str) -> ExternalSourceSummary {
        ExternalSourceSummary {
            id: id.to_owned(),
            name: if self.name.is_empty() {
                match self.connection.kind {
                    ExternalSourceKind::WebDav => "WebDAV",
                    ExternalSourceKind::Navidrome => "Navidrome",
                }
                .to_owned()
            } else {
                self.name.clone()
            },
            kind: self.connection.kind,
            server_url: self.connection.server_url.clone(),
        }
    }
}

impl ExternalSourceStore {
    pub(crate) fn resolve(&self, root: &str) -> Result<Option<ExternalSourceConfig>> {
        let Some(binding) = self.libraries.get(root) else {
            return Ok(None);
        };
        let profile = self
            .connections
            .get(&binding.source_id)
            .context("external connection unavailable")?;
        let mut connection = profile.connection.clone();
        match &binding.scope {
            ExternalLibraryScope::WebDav { path } => {
                ensure!(
                    connection.kind == ExternalSourceKind::WebDav,
                    "external scope kind mismatch"
                );
                connection.server_url = webdav::href_url(&connection, path)?.to_string();
            }
            ExternalLibraryScope::Navidrome { music_folder_id } => {
                ensure!(
                    connection.kind == ExternalSourceKind::Navidrome,
                    "external scope kind mismatch"
                );
                connection.music_folder_id = music_folder_id.clone();
            }
        }
        Ok(Some(ExternalSourceConfig {
            connection,
            auto_update: binding.auto_update,
        }))
    }
}
