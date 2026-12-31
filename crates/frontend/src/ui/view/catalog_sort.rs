//! 目录、音乐库与精确搜索共用同一组选项。生成菜单与解释下标走同一条路径。
use crate::{i18n::I18n, ui::widget::sort_dialog::SortDialogOption};
use lianyin_share::structs::{
    invoke::remote_library_sort_is_supported,
    music_list::{SortField, SortOrder},
    query::{AlbumSortField, ArtistSortField},
};

type Choice<F> = (F, SortOrder, &'static str);

pub(super) fn songs() -> impl Iterator<Item = Choice<SortField>> {
    [
        (SortField::Title, SortOrder::Asc, "sort-title-asc"),
        (SortField::Title, SortOrder::Desc, "sort-title-desc"),
        (SortField::Artist, SortOrder::Asc, "sort-artist-asc"),
        (SortField::Artist, SortOrder::Desc, "sort-artist-desc"),
        (SortField::Album, SortOrder::Asc, "sort-album-asc"),
        (SortField::Album, SortOrder::Desc, "sort-album-desc"),
        (SortField::Duration, SortOrder::Asc, "sort-duration-asc"),
        (SortField::Duration, SortOrder::Desc, "sort-duration-desc"),
        (SortField::DateAdded, SortOrder::Asc, "sort-date-added-asc"),
        (SortField::DateAdded, SortOrder::Desc, "sort-date-added-desc"),
    ]
    .into_iter()
}

pub(super) fn albums() -> impl Iterator<Item = Choice<AlbumSortField>> {
    [
        (AlbumSortField::Name, SortOrder::Asc, "sort-name-asc"),
        (AlbumSortField::Name, SortOrder::Desc, "sort-name-desc"),
        (AlbumSortField::Artist, SortOrder::Asc, "sort-artist-asc"),
        (AlbumSortField::Artist, SortOrder::Desc, "sort-artist-desc"),
        (AlbumSortField::TrackCount, SortOrder::Asc, "sort-track-count-asc"),
        (AlbumSortField::TrackCount, SortOrder::Desc, "sort-track-count-desc"),
    ]
    .into_iter()
}

pub(super) fn artists() -> impl Iterator<Item = Choice<ArtistSortField>> {
    [
        (ArtistSortField::Name, SortOrder::Asc, "sort-name-asc"),
        (ArtistSortField::Name, SortOrder::Desc, "sort-name-desc"),
        (ArtistSortField::TrackCount, SortOrder::Asc, "sort-track-count-asc"),
        (ArtistSortField::TrackCount, SortOrder::Desc, "sort-track-count-desc"),
    ]
    .into_iter()
}

pub(super) fn library(remote: bool) -> impl Iterator<Item = Choice<SortField>> {
    songs()
        .chain([
            (SortField::FileModified, SortOrder::Asc, "sort-file-modified-asc"),
            (SortField::FileModified, SortOrder::Desc, "sort-file-modified-desc"),
        ])
        .filter(move |(field, _, _)| !remote || remote_library_sort_is_supported(*field))
}

pub(super) fn options<F: PartialEq>(
    i18n: &I18n,
    choices: impl Iterator<Item = Choice<F>>,
    current: (F, SortOrder),
) -> Vec<SortDialogOption> {
    choices
        .map(|(field, order, key)| SortDialogOption {
            label: i18n.t(key),
            is_current: (field, order) == current,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_sort_keeps_local_file_fields_out_of_remote_requests() {
        let local: Vec<_> = library(false).collect();
        let remote: Vec<_> = library(true).collect();
        assert!(remote.iter().any(|(field, _, _)| *field == SortField::Duration));
        for field in [SortField::DateAdded, SortField::FileModified] {
            assert!(local.iter().any(|choice| choice.0 == field));
            assert!(remote.iter().all(|choice| choice.0 != field));
        }
    }
}
