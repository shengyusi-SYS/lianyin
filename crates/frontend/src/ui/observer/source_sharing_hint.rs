//! Submitted content may need ordinary sharing settings. Reuse the existing
//! actionable toast without waiting for confirmation or changing settings.
use bevy::{prelude::*, ui::InteractionDisabled, ui_widgets::observe};
use fluent_bundle::FluentArgs;
use ui_widget::design_system as ds;
use ui_widget::{
    TapActivate,
    controls::toast::{ToastContainer, ToastLevel, toast_item_bundle},
};

use crate::{
    i18n::I18n,
    plugin::DeferredTask,
    router_setup::{
        PageArgs, PageLink, PageNavigator, R_LIBRARY, R_MUSICLISTS, R_SETTINGS_NETWORK, handle_page_link, page_location,
    },
};

use crate::ui::ui_event::SourceSharingHint;

pub(super) fn on_source_sharing_hint(
    event: On<SourceSharingHint>,
    containers: Query<Entity, With<ToastContainer>>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    let Ok(container) = containers.single() else { return };
    let hint = &event.0;
    let mut message = i18n.t("zone-source-sharing-added");
    let mut actions = Vec::new();
    if hint.missing_permissions {
        let mut args = FluentArgs::new();
        args.set("host", hint.host_name.clone());
        message.push('\n');
        message.push_str(&i18n.t_args("zone-source-sharing-permission", &args));
        actions.push(("zone-source-sharing-open-permissions", R_SETTINGS_NETWORK));
    }
    if hint.unshared_music_count > 0 {
        let mut args = FluentArgs::new();
        args.set("count", hint.unshared_music_count as i64);
        message.push('\n');
        message.push_str(&i18n.t_args("zone-source-sharing-content", &args));
        actions.extend([
            ("zone-source-sharing-open-libraries", R_LIBRARY),
            ("zone-source-sharing-open-musiclists", R_MUSICLISTS),
        ]);
    }
    let notification = commands
        .spawn((
            toast_item_bundle(&message, &ToastLevel::Info, 10000),
            ChildOf(container),
            crate::ui::layout::OrdinarySkinScope,
        ))
        .id();
    commands.queue(move |world: &mut World| {
        let children = world
            .get::<Children>(notification)
            .map(|children| children.iter().collect::<Vec<_>>())
            .unwrap_or_default();
        if let Some(mut node) = world.get_mut::<Node>(notification) {
            node.flex_direction = FlexDirection::Column;
        }
        let message_row = world
            .spawn(Node {
                align_items: AlignItems::FlexStart,
                row_gap: Val::Px(12.0),
                column_gap: Val::Px(12.0),
                width: Val::Percent(100.0),
                min_width: Val::Px(0.0),
                ..default()
            })
            .id();
        world.entity_mut(message_row).add_children(&children);
        world.entity_mut(notification).add_child(message_row);
    });
    commands.entity(notification).with_children(|parent| {
        parent
            .spawn(Node {
                flex_wrap: FlexWrap::Wrap,
                row_gap: Val::Px(8.0),
                column_gap: Val::Px(8.0),
                width: Val::Percent(100.0),
                ..default()
            })
            .with_children(|parent| {
                for (label, route) in actions {
                    parent.spawn((
                        ds::labelled_button(i18n.t(label), ds::ButtonKind::Ghost, None),
                        (
                            PageLink::push(page_location(route, PageArgs::new())),
                            observe(
                                move |event: On<TapActivate>,
                                      links: Query<&PageLink>,
                                      mut navigation: PageNavigator,
                                      mut commands: Commands| {
                                    handle_page_link(event.entity, &links, &mut navigation);
                                    commands
                                        .entity(notification)
                                        .insert((Visibility::Hidden, InteractionDisabled));
                                    commands.trigger(DeferredTask::next(move |commands| {
                                        commands.entity(notification).try_despawn();
                                    }));
                                },
                            ),
                        ),
                    ));
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router_setup::{
        PageNavigationState, TestNavigationPlugin, push_page_fixture, test_support::settle_navigation,
    };
    use lianyin_share::structs::zone_control::ZoneSourceSharingHint;

    #[test]
    fn zone_shared_source_hint_preserves_page_until_existing_settings_action() {
        // T2: real toast, button observer and navigation; synthetic committed hint.
        let mut app = App::new();
        app.insert_resource(crate::i18n::build_i18n("en"))
            .add_plugins(TestNavigationPlugin)
            .add_observer(on_source_sharing_hint);
        let container = app.world_mut().spawn(ToastContainer).id();
        app.update();
        push_page_fixture(app.world_mut(), R_LIBRARY, PageArgs::new());
        settle_navigation(&mut app);
        app.world_mut().trigger(SourceSharingHint(ZoneSourceSharingHint {
            target: lianyin_share::structs::zone_control::ZoneTarget {
                host_endpoint_id: "0101010101010101010101010101010101010101010101010101010101010101"
                    .parse()
                    .unwrap(),
                zone_id: "shared".into(),
            },
            host_name: "Living room".into(),
            missing_permissions: true,
            unshared_music_count: 2,
        }));
        app.world_mut().flush();
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id,
            R_LIBRARY,
        );
        let notification = app.world().get::<Children>(container).unwrap()[0];
        let world = app.world_mut();
        let message = world
            .query::<&Text>()
            .iter(world)
            .map(|text| text.0.clone())
            .collect::<Vec<_>>();
        assert!(
            message
                .iter()
                .any(|text| text.contains("Living room") && text.contains("2 tracks"))
        );
        let links = world
            .query::<(Entity, &PageLink)>()
            .iter(world)
            .map(|(entity, link)| (entity, link.location().unwrap().path().to_owned()))
            .collect::<Vec<_>>();
        let mut destinations = links.iter().map(|(_, path)| path.as_str()).collect::<Vec<_>>();
        destinations.sort_unstable();
        assert_eq!(destinations, ["/connection/network", "/library", "/musiclists"]);
        let permission_button = links.iter().find(|(_, path)| path == "/connection/network").unwrap().0;
        world.trigger(TapActivate {
            entity: permission_button,
        });
        world.flush();
        assert_eq!(world.get::<Visibility>(notification), Some(&Visibility::Hidden));
        settle_navigation(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id,
            R_SETTINGS_NETWORK,
        );
    }
}
