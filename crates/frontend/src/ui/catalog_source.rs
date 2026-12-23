//! 目录详情的路由身份与播放来源。对象 ID 用于查询，原始名称用于展示与播放上下文。
use crate::router_setup::{PageArgs, R_ALBUM_DETAIL, R_ARTIST_DETAIL};
use lianyin_share::structs::{
    invoke::{CompleteSourceDescriptor, PlaySourceContext, QueueSourceDescriptor, SourceSortDescriptor},
    music::MusicId,
    music_list::{SortField, SortOrder},
    query::{CatalogObjectRef, CatalogViewScope},
};

/// Personal directories and the collected tabs use distinct catalog scopes.
#[derive(bevy::prelude::Component, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MusicView {
    #[default]
    Personal,
    Collected,
}

impl MusicView {
    pub(crate) fn read(params: &PageArgs) -> Self {
        if params.raw("scope") == Some("collected") {
            Self::Collected
        } else {
            Self::Personal
        }
    }
    pub(crate) fn args(self) -> PageArgs {
        match self {
            Self::Personal => PageArgs::new(),
            Self::Collected => PageArgs::from([("scope", "collected")]),
        }
    }
    pub(crate) fn personal(self) -> bool {
        self == Self::Personal
    }
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Personal => "music-index-songs",
            Self::Collected => "songs-title",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum DetailKind {
    Album { album_artist: Option<String> },
    Artist,
}

#[derive(Clone, Debug)]
pub(crate) struct CatalogSource {
    pub kind: DetailKind,
    pub name: String,
    pub catalog: Option<CatalogObjectRef>,
}

impl CatalogSource {
    pub fn album(params: &PageArgs) -> Self {
        Self::from_params(
            DetailKind::Album {
                album_artist: params.raw("album_artist").map(str::to_owned),
            },
            params,
        )
    }

    pub fn artist(params: &PageArgs) -> Self {
        Self::from_params(DetailKind::Artist, params)
    }

    fn from_params(kind: DetailKind, params: &PageArgs) -> Self {
        let catalog = params
            .raw("object_id")
            .filter(|id| !id.is_empty())
            .map(|id| CatalogObjectRef {
                object_id: id.into(),
                scope: CatalogViewScope {
                    personal: params.raw("personal") == Some("true"),
                    endpoint_id: params.raw("endpoint_id").map(str::to_owned),
                    library_id: params.raw("library_id").unwrap_or_default().into(),
                    has_file: params.raw("has_file") != Some("false"),
                },
            });
        let name = params
            .raw("display_name")
            .or_else(|| params.raw("name"))
            .unwrap_or_default()
            .to_owned();
        Self { kind, name, catalog }
    }

    pub fn playback(self, music_ids: Vec<MusicId>) -> (PlaySourceContext, QueueSourceDescriptor) {
        let sort = SourceSortDescriptor {
            field: SortField::Album,
            order: SortOrder::Asc,
        };
        let visible_music_ids_hint = music_ids.clone();
        let (context, descriptor) = match self.kind {
            DetailKind::Album { album_artist } => (
                PlaySourceContext::Album {
                    album_name: self.name.clone(),
                    music_ids,
                },
                CompleteSourceDescriptor::Album {
                    catalog: self.catalog,
                    album_name: self.name,
                    album_artist,
                    sort,
                    visible_music_ids_hint,
                },
            ),
            DetailKind::Artist => (
                PlaySourceContext::Artist {
                    artist_name: self.name.clone(),
                    music_ids,
                },
                CompleteSourceDescriptor::Artist {
                    catalog: self.catalog,
                    artist_name: self.name,
                    sort,
                    visible_music_ids_hint,
                },
            ),
        };
        (context, QueueSourceDescriptor::Complete(descriptor))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DetailRouteTarget<'a> {
    Album { album_name: &'a str, album_artist: &'a str },
    Artist { name: &'a str },
}

pub(crate) fn detail_route(
    target: DetailRouteTarget<'_>,
    reference: Option<&CatalogObjectRef>,
    cover: &str,
) -> (&'static str, PageArgs) {
    let mut params = PageArgs::new();
    let (route, name) = match target {
        DetailRouteTarget::Album {
            album_name,
            album_artist,
        } => {
            params.insert("album_artist", album_artist);
            (R_ALBUM_DETAIL, album_name)
        }
        DetailRouteTarget::Artist { name } => (R_ARTIST_DETAIL, name),
    };
    if let Some(reference) = reference.filter(|r| !r.object_id.is_empty()) {
        params.insert("name", reference.object_id.as_str());
        params.insert("display_name", name);
        params.insert("object_id", reference.object_id.as_str());
        if let Some(endpoint) = &reference.scope.endpoint_id {
            params.insert("endpoint_id", endpoint.as_str());
        }
        params.insert("library_id", reference.scope.library_id.as_str());
        if reference.scope.personal {
            params.insert("personal", "true");
        }
        params.insert("has_file", if reference.scope.has_file { "true" } else { "false" });
        if !cover.is_empty() {
            params.insert("cover_hash_hint", cover);
        }
    } else {
        params.insert("name", name);
    }
    (route, params)
}
