use bevy::prelude::*;
use bevy_flair::prelude::ClassList;

#[derive(Component)]
pub(crate) struct CatalogEmptyHint;

pub(crate) fn catalog_status_title(label: impl Bundle) -> impl Bundle {
    (
        label,
        TextLayout::justify(Justify::Center),
        ClassList::new("catalog-empty-title"),
    )
}

/// Omit the hint row when no secondary message is needed. Search supplies
/// an initially empty string so its hint can be updated in place.
pub(crate) fn catalog_empty(title: String, hint: impl Into<Option<String>>) -> impl Bundle {
    catalog_status(Text::new(title), hint.into())
}

pub(crate) fn catalog_status(label: impl Bundle, hint: Option<String>) -> impl Bundle {
    (
        Name::new("empty_state_card"),
        Node::default(),
        ClassList::new("catalog-empty"),
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            parent.spawn(catalog_status_title(label));
            if let Some(hint) = hint {
                parent.spawn((
                    CatalogEmptyHint,
                    Text::new(hint),
                    TextLayout::justify(Justify::Center),
                    ClassList::new("catalog-empty-hint"),
                ));
            }
        })),
    )
}

pub(crate) fn current(world: &World, rows: Entity) -> Option<Entity> {
    ui_widget::retained::rows::<crate::ui::catalog_refresh::CatalogEmptyState>(world, rows)
        .next()
        .map(|(panel, _)| panel)
}

pub(crate) fn show(world: &mut World, rows: Entity, panel: Entity) {
    world
        .entity_mut(panel)
        .insert(crate::ui::catalog_refresh::CatalogEmptyState);
    ui_widget::retained::sync(world, rows, &[panel], rows);
}

/// The message is fixed for this retained section. Dynamic provider labels use
/// the same panel and update their caption on the existing text entity.
pub(crate) fn show_message(world: &mut World, rows: Entity, title: &str, hint: Option<&str>) {
    if current(world, rows).is_some() {
        return;
    }
    let i18n = world.resource::<crate::i18n::I18n>();
    let panel = world
        .spawn(catalog_empty(i18n.t(title), hint.map(|key| i18n.t(key))))
        .id();
    show(world, rows, panel);
}
