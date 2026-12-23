//! Application page arguments. The router owns locations and history; this module only encodes business input.
use bevy_ui_router::prelude::RouteLocation;
use std::{collections::BTreeMap, str::FromStr};

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct PageArgs(BTreeMap<String, String>);
impl PageArgs {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.0.insert(key.into(), value.into());
    }
    pub fn raw(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
    pub fn get<T: FromStr>(&self, key: &str) -> Option<T> {
        self.raw(key)?.parse().ok()
    }
    pub fn from_location(location: &RouteLocation) -> Self {
        let mut args = Self(
            url::form_urlencoded::parse(location.search().unwrap_or("").trim_start_matches('?').as_bytes())
                .into_owned()
                .collect(),
        );
        if let Some(category) = location.path().strip_prefix("/settings/") {
            if super::SETTINGS_CATEGORIES.iter().any(|(_, name)| *name == category) {
                args.insert("tab", category);
            }
        }
        match location.path() {
            "/connection/network" | "/settings/network" => args.insert("tab", "network"),
            "/connection/audio" | "/settings/audio" => args.insert("tab", "audio"),
            "/connection/outputs" => {
                args.insert("tab", "audio");
                args.insert("section", "outputs");
            }
            _ => {}
        }
        args
    }
}
impl<K: Into<String>, V: Into<String>, const N: usize> From<[(K, V); N]> for PageArgs {
    fn from(values: [(K, V); N]) -> Self {
        Self(values.into_iter().map(|(k, v)| (k.into(), v.into())).collect())
    }
}

/// Stable application destinations; query fields preserve empty and non-path identities.
pub fn page_location(route: &str, mut args: PageArgs) -> RouteLocation {
    let route = if route == super::R_SETTINGS {
        match args.raw("tab") {
            Some("audio") if args.raw("section") == Some("outputs") => super::R_CONNECTION_OUTPUTS,
            Some("audio") => super::R_CONNECTION,
            Some("network") => super::R_SETTINGS_NETWORK,
            _ => route,
        }
    } else {
        route
    };
    let connection_path = super::CONNECTION_CATEGORIES
        .iter()
        .find(|(id, _)| *id == route)
        .map(|(_, path)| *path);
    if connection_path.is_some() || route == super::R_CONNECTION {
        args.0.remove("tab");
        if route == super::R_CONNECTION_OUTPUTS {
            args.0.remove("section");
        }
    }
    let path = connection_path.map(str::to_owned).unwrap_or_else(|| match route {
        super::R_COLLECTED => "/music/collected".to_owned(),
        super::R_HOME => "/".to_owned(),
        super::R_SONG_DETAIL => "/song".to_owned(),
        super::R_ALBUM_DETAIL => "/album".to_owned(),
        super::R_ARTIST_DETAIL => "/artist".to_owned(),
        super::R_LIBRARY_DETAIL => "/library-detail".to_owned(),
        super::R_PLAYLIST_DETAIL => "/playlist".to_owned(),
        super::R_MUSICLIST_DETAIL => "/musiclist".to_owned(),
        _ => super::SETTINGS_CATEGORIES
            .iter()
            .find(|(id, _)| *id == route)
            .map_or_else(|| format!("/{route}"), |(_, category)| format!("/settings/{category}")),
    });
    let location = RouteLocation::new(path);
    if args.0.is_empty() {
        return location;
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(args.0)
        .finish();
    location.with_search(query)
}

pub(super) fn canonical_legacy_location(location: &RouteLocation) -> Option<RouteLocation> {
    let path = location.path();
    let (route, args) = match path {
        "/resources" => (super::R_LIBRARY, PageArgs::from([("view", "live")])),
        "/music/playlists" => (super::R_PLAYLISTS, PageArgs::from_location(location)),
        "/music" | "/songs" | "/artists" | "/albums" => {
            let mut args = PageArgs::from_location(location);
            if args.raw("scope") != Some("collected") {
                return None;
            }
            args.0.remove("scope");
            match path {
                "/artists" => args.insert("view", "artists"),
                "/albums" => args.insert("view", "albums"),
                _ => {
                    args.0.remove("view");
                }
            }
            (super::R_COLLECTED, args)
        }
        "/settings" | "/settings/network" | "/settings/audio" | "/connection/audio" => {
            let args = PageArgs::from_location(location);
            if !matches!(args.raw("tab"), Some("audio" | "network")) {
                return None;
            }
            (super::R_SETTINGS, args)
        }
        _ => return None,
    };
    let mut target = page_location(route, args);
    if let Some(fragment) = location.fragment() {
        target = target.with_fragment(fragment);
    }
    Some(target)
}

/// Snapshot the existing library context into this navigation, including its source.
/// This keeps serial queued requests and Back independent of later clicks.
pub fn library_detail_args(meta: &lianyin_share::structs::library::LibraryMeta, endpoint: Option<&str>) -> PageArgs {
    let mut args = PageArgs::from([
        ("lib_id", meta.id.clone()),
        ("path", meta.path.clone()),
        ("name", meta.name.clone()),
        ("cover_hash", meta.cover_hash.clone()),
    ]);
    if let Some(endpoint) = endpoint {
        args.insert("endpoint_id", endpoint);
    }
    args
}
pub(super) fn library_context(args: &PageArgs) -> Option<super::ResLibraryDetailContext> {
    Some(super::ResLibraryDetailContext {
        meta: Some(lianyin_share::structs::library::LibraryMeta {
            id: args.raw("lib_id")?.to_owned(),
            path: args.raw("path")?.to_owned(),
            name: args.raw("name")?.to_owned(),
            cover_hash: args.raw("cover_hash")?.to_owned(),
        }),
        endpoint_id: args.raw("endpoint_id").map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn page_arguments_preserve_business_identity() {
        let location = page_location(
            crate::router_setup::R_ALBUM_DETAIL,
            PageArgs::from([("name", "AC/DC + 100%?"), ("album_artist", "")]),
        );
        assert_eq!(location.path(), "/album");
        let decoded = PageArgs::from_location(&location);
        assert_eq!(decoded.raw("name"), Some("AC/DC + 100%?"));
        assert_eq!(decoded.raw("album_artist"), Some(""));
        assert_eq!(decoded.raw("absent"), None);
        let artist = page_location(crate::router_setup::R_ARTIST_DETAIL, PageArgs::from([("name", "")]));
        assert_eq!(artist.path(), "/artist");
        assert_eq!(PageArgs::from_location(&artist).raw("name"), Some(""));
        let settings = page_location(crate::router_setup::R_SETTINGS, PageArgs::from([("tab", "audio")]));
        assert_eq!(settings.path(), "/connection");
        assert!(settings.search().is_none());
    }
}
