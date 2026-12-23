//! Display-only names. Stored names and protocol metadata remain untouched.
use crate::i18n::I18n;
use lianyin_share::structs::{
    library::Library,
    music_list::{ListKind, MusicList},
    sharing::SharedContentMode,
};

/// Exact source identity supplied by the owning local/remote read path.
/// A cloned collection is an independent user object, never a system label.
pub(crate) fn musiclist_display_name(i18n: &I18n, list: &MusicList, origin: Option<(&str, &str)>) -> String {
    let origin = match list.source_data.as_ref() {
        Some(source) if source.mode == SharedContentMode::Favorited => {
            Some((source.origin_endpoint_id.as_str(), source.origin_id.as_str()))
        }
        Some(_) => None,
        None if list.source_mode.is_none() => origin,
        None => None,
    };
    let is_default = list.kind == ListKind::Collection
        && origin.is_some_and(|(owner, id)| !owner.is_empty() && id == format!("{owner}:Favorites"));
    if is_default && list.name == "喜欢的音乐" {
        i18n.t("musiclist-default-favorites")
    } else {
        list.name.clone()
    }
}

/// Avoid an identity request when none of the saved names need projection.
pub(crate) fn needs_local_name_identity(list: &MusicList) -> bool {
    list.name == "喜欢的音乐"
        && list.kind == ListKind::Collection
        && list.source_data.is_none()
        && list.source_mode.is_none()
}

pub(crate) fn library_display_name(i18n: &I18n, library: &Library) -> String {
    if library.private.is_default && library.meta.name == "主库" {
        i18n.t("library-default-name")
    } else {
        library.meta.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::build_i18n;
    use lianyin_share::structs::sharing::ContentSource;

    #[test]
    fn system_names_follow_locale_without_changing_saved_names() {
        for (locale, favorites, library_name) in
            [("zh-CN", "喜欢的音乐", "主库"), ("en", "Liked music", "Main library")]
        {
            let i18n = build_i18n(locale);
            let mut list = MusicList {
                id: "owner:Favorites".into(),
                kind: ListKind::Collection,
                name: "喜欢的音乐".into(),
                ..Default::default()
            };
            assert_eq!(
                musiclist_display_name(&i18n, &list, Some(("owner", &list.id))),
                favorites
            );
            assert_eq!(list.name, "喜欢的音乐");
            assert_eq!(
                musiclist_display_name(&i18n, &list, Some(("another", &list.id))),
                "喜欢的音乐"
            );
            list.id = "ordinary".into();
            assert_eq!(
                musiclist_display_name(&i18n, &list, Some(("owner", &list.id))),
                "喜欢的音乐"
            );
            list.id = "owner:Favorites".into();
            list.name = "My old favorites".into();
            assert_eq!(
                musiclist_display_name(&i18n, &list, Some(("owner", &list.id))),
                "My old favorites"
            );
            list.name = "喜欢的音乐".into();
            list.source_data = Some(ContentSource {
                auto_update: true,
                origin_endpoint_id: "owner".into(),
                origin_id: "owner:Favorites".into(),
                mode: SharedContentMode::Cloned,
                ..Default::default()
            });
            assert_eq!(
                musiclist_display_name(&i18n, &list, Some(("owner", &list.id))),
                "喜欢的音乐"
            );
            list.source_data.as_mut().unwrap().mode = SharedContentMode::Favorited;
            assert_eq!(musiclist_display_name(&i18n, &list, None), favorites);
            let mut library = Library::empty("library".into());
            library.meta.name = "主库".into();
            assert_eq!(library_display_name(&i18n, &library), "主库");
            library.private.is_default = true;
            assert_eq!(library_display_name(&i18n, &library), library_name);
            assert_eq!(library.meta.name, "主库");
            library.meta.name = "My archive".into();
            assert_eq!(library_display_name(&i18n, &library), "My archive");
        }
    }
}
