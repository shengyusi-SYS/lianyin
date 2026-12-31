use super::*;
use lianyin_share::structs::library::LibraryMeta;

fn library(id: &str) -> Library {
    Library {
        meta: LibraryMeta {
            id: id.into(),
            name: id.into(),
            ..default()
        },
        ..default()
    }
}

// T2: render the production refresh CQ, then keep actual card and scroll identities
// across an equal reply and a membership/metadata update. No disk or backend access.
#[test]
fn local_refresh_preserves_scroll_and_unchanged_cards() {
    #[derive(Resource, Default)]
    struct ActionResult(Option<(String, Option<lianyin_share::structs::sharing::ContentSource>, u64)>);
    let mut app = App::new();
    app.init_resource::<ActionResult>().add_observer(
        |ev: On<crate::ui::ui_event::OpenLocalLibraryActionsDialog>, mut result: ResMut<ActionResult>| {
            result.0 = Some((ev.library_name.clone(), ev.source.clone(), ev.fallback_music_count));
        },
    );
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy::scene::ScenePlugin))
        .init_asset::<bevy_resvg::prelude::SvgAsset>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<RootLibraryStatsCache>();
    let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(WidgetLibItem::for_test(icons.clone()));
    app.insert_resource(ResSvgIcons { icons });
    let root = app.world_mut().spawn(UiLibList).id();
    let a = library("a");
    let b = library("b");
    libs_command(CommandQueue::default(), vec![a.clone(), b.clone()]).apply(app.world_mut());
    let cards: std::collections::HashMap<_, _> = app
        .world_mut()
        .query::<(Entity, &crate::ui::widget::lib_item::UiLibraryItem)>()
        .iter(app.world())
        .map(|(entity, item)| (item.meta.id.clone(), entity))
        .collect();
    let viewport = app
        .world_mut()
        .query_filtered::<Entity, With<bevy_ui_router::prelude::RouteScroll>>()
        .single(app.world())
        .unwrap();
    app.world_mut().get_mut::<ScrollPosition>(viewport).unwrap().y = 72.0;
    let descendants: Vec<_> = app
        .world_mut()
        .query::<&Children>()
        .query(app.world())
        .iter_descendants(cards["b"])
        .collect();
    let menu = descendants
        .iter()
        .copied()
        .find(|entity| {
            app.world()
                .get::<Name>(*entity)
                .is_some_and(|name| name.as_str() == "local_library_details")
        })
        .unwrap();
    app.world_mut().clear_trackers();

    libs_command(CommandQueue::default(), vec![a.clone(), b.clone()]).apply(app.world_mut());
    assert!(
        app.world().get_entity(cards["a"]).is_ok(),
        "an equal refresh must retain the card"
    );
    assert_eq!(app.world().get::<ScrollPosition>(viewport).unwrap().y, 72.0);
    assert!(
        !app.world()
            .entity(viewport)
            .get_ref::<ScrollPosition>()
            .unwrap()
            .is_changed()
    );

    let text_nodes: Vec<_> = descendants
        .iter()
        .copied()
        .filter(|entity| app.world().get::<Text>(*entity).is_some())
        .collect();
    for entity in text_nodes {
        assert!(
            !app.world().entity(entity).get_ref::<Text>().unwrap().is_changed(),
            "equal card fields stay clean"
        );
    }
    let mut updated = b;
    updated.meta.name = "Updated B".into();
    updated.private.shared = true;
    updated.private.scrape_ready = true;
    updated.stats.music_count = 9;
    let c = library("c");
    libs_command(CommandQueue::default(), vec![updated, c]).apply(app.world_mut());
    assert!(app.world().get_entity(cards["a"]).is_err());
    let card = cards["b"];
    app.world_mut().trigger(TapActivate { entity: menu });
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<ActionResult>().0,
        Some(("Updated B".into(), None, 9))
    );
    assert!(descendants.iter().any(|entity| {
        app.world()
            .get::<Text>(*entity)
            .is_some_and(|text| text.as_str() == "Updated B")
    }));
    assert_eq!(
        app.world()
            .get::<crate::ui::widget::lib_item::UiLibraryItem>(card)
            .unwrap()
            .meta
            .name,
        "Updated B"
    );
    assert_eq!(app.world().get::<ScrollPosition>(viewport).unwrap().y, 72.0);
    let rows = app.world().get::<ChildOf>(cards["b"]).unwrap().parent();
    let panel = ui_widget::find_retained_section(app.world(), viewport, &super::LibrarySection::Local).unwrap();
    let mut parents = app.world_mut().query::<&ChildOf>();
    assert!(
        parents
            .query(app.world())
            .iter_ancestors(rows)
            .any(|entity| entity == panel)
    );
    let children = app.world().get::<Children>(rows).unwrap();
    assert_eq!(children.len(), 2);
    assert_eq!(children[0], card);
    assert_eq!(
        app.world()
            .get::<crate::ui::widget::lib_item::UiLibraryItem>(children[1])
            .unwrap()
            .meta
            .id,
        "c"
    );
    assert!(app.world().get::<Children>(root).unwrap().contains(&viewport));

    use bevy::input_focus::{FocusCause, InputFocus};
    app.init_resource::<InputFocus>();
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(menu, FocusCause::Navigated);
    libs_command(CommandQueue::default(), Vec::new()).apply(app.world_mut());
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(rows));
    let empty = empty_state::current(app.world(), rows).unwrap();
    libs_command(CommandQueue::default(), Vec::new()).apply(app.world_mut());
    assert_eq!(empty_state::current(app.world(), rows), Some(empty));
    assert!(
        app.world().get_entity(viewport).is_ok(),
        "empty content must retain the actual scroll target"
    );
    assert!(app.world().get_entity(card).is_err());
    assert!(
        app.world_mut()
            .query::<&crate::ui::widget::lib_item::UiLibraryItem>()
            .iter(app.world())
            .next()
            .is_none()
    );
}
