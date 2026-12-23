//! Compact library and playlist rows keep their identity when counts change.
use bevy::{picking::Pickable, prelude::*};
use bevy_flair::prelude::ClassList;
use ui_widget::design_system as ds;

use crate::i18n::I18n;

pub(crate) fn track_count(i18n: &I18n, count: u64) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("count", count as i64);
    i18n.t_args("music-index-track-count", &args)
}

pub(crate) fn row() -> impl Bundle {
    let (button, hover, tab, mut classes) = ds::button_root(ds::ButtonKind::Ghost);
    classes.add("home-collection-row");
    (button, hover, tab, classes, Node::default())
}

pub(crate) fn title(text: String) -> impl Bundle {
    (
        Text::new(text),
        TextLayout::no_wrap(),
        Node::default(),
        ClassList::new("home-collection-name"),
        Pickable::IGNORE,
    )
}

pub(crate) fn count(text: String) -> impl Bundle {
    (
        Text::new(text),
        TextLayout::no_wrap(),
        Node::default(),
        ClassList::new("home-collection-count"),
        Pickable::IGNORE,
    )
}
