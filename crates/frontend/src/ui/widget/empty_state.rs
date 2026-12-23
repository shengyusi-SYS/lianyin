use bevy::prelude::*;
use bevy_flair::prelude::ClassList;

/// The shared catalog empty state replaces the list, including its surface.
pub(crate) fn catalog_empty(title: String, hint: String) -> impl Bundle {
    (
        Name::new("empty_state_card"),
        Node::default(),
        ClassList::new("catalog-empty"),
        children![
            (
                Text::new(title),
                TextLayout::justify(Justify::Center),
                ClassList::new("catalog-empty-title"),
            ),
            (
                Text::new(hint),
                TextLayout::justify(Justify::Center),
                ClassList::new("catalog-empty-hint"),
            )
        ],
    )
}
