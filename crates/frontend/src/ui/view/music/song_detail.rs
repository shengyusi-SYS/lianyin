//! Collected track uses the same detail content and file actions as the dialog.
use crate::{
    i18n::I18n,
    plugin::svg_icon::ResSvgIcons,
    router_setup::{PageArgs, PageLink, R_SONG_DETAIL, page_location},
    ui::widget::music_detail_dialog::mount_music_detail_page,
};
use bevy::prelude::*;
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::music::MusicId;

pub(super) fn link(id: &MusicId, member: Option<i64>) -> PageLink {
    let mut args = PageArgs::from([("id", id.to_string())]);
    if let Some(member) = member {
        args.insert("member", member.to_string());
    }
    PageLink::push(page_location(R_SONG_DETAIL, args))
}

pub(crate) fn build(world: &mut World, parent: Entity, args: &PageArgs) -> Entity {
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let page = world
        .spawn((
            ChildOf(parent),
            Name::new("song-detail-page"),
            super::catalog_workspace(),
        ))
        .id();
    let (scroll_style, _) = super::catalog_scroll_style();
    let scroll = world
        .spawn((
            ChildOf(page),
            scroll_style,
            crate::ui::viewport::ViewportWidthLayout(|node, width, size| {
                let gutter = crate::ui::layout::ordinary_page_inset(width, size);
                node.padding.left = px(gutter);
                node.padding.right = px(gutter);
            }),
            ui_widget::EnhancedScroll,
            crate::ui::layout::ShellScrollEnd(24.0),
        ))
        .id();
    let navigation = world
        .spawn((
            ChildOf(scroll),
            ClassList::new("ordinary-song-detail-navigation"),
            Node::default(),
            children![super::catalog_back(&i18n, &icons)],
        ))
        .id();
    let body = world.spawn((ChildOf(scroll), Node::default())).id();
    if let Some(id) = args.raw("id").and_then(|id| MusicId::try_from(id.to_owned()).ok()) {
        let back = world
            .get::<Children>(navigation)
            .map_or(navigation, |children| children[0]);
        mount_music_detail_page(world, body, back, id, args.raw("member").and_then(|id| id.parse().ok()));
    } else {
        world.spawn((
            ChildOf(body),
            Text::new(i18n.t("music-song-unavailable")),
            ClassList::new("ordinary-song-stat"),
        ));
    }
    page
}
