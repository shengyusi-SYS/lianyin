//! Submitted content may need ordinary sharing settings. Reuse the existing
//! actionable toast without waiting for confirmation or changing settings.
use crate::{
    i18n::I18n,
    router_setup::{PageArgs, PageLink, R_LIBRARY, R_MUSICLISTS, R_SETTINGS_NETWORK, page_location},
};
use bevy::prelude::*;
use fluent_bundle::FluentArgs;
use ui_widget::controls::toast::{ToastContainer, ToastLevel, dismiss_on_activate, toast_item_bundle};
use ui_widget::design_system as ds;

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
    let mut toast = commands.spawn((
        toast_item_bundle(&message, &ToastLevel::Info, 10000),
        ChildOf(container),
    ));
    if actions.is_empty() {
        return;
    }
    let notification = toast.id();
    toast.with_children(|parent| {
        parent
            .spawn(Node {
                flex_wrap: FlexWrap::Wrap,
                row_gap: Val::Px(8.0),
                column_gap: Val::Px(8.0),
                max_width: Val::Px(336.0),
                flex_shrink: 0.0,
                ..default()
            })
            .with_children(|row| {
                for (label, route) in actions {
                    row.spawn((
                        ds::labelled_button(i18n.t(label), ds::ButtonKind::Ghost, None),
                        PageLink::push(page_location(route, PageArgs::new())),
                        dismiss_on_activate(notification),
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
    use ui_widget::TapActivate;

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
        assert!(world.get_entity(notification).is_err());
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
