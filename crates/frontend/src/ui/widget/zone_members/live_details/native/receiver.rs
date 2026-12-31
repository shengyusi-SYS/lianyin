//! This panel only owns the visible controls. The host outlives the dialog.
use super::*;
use ui_widget::ShowToast;

#[derive(Component)]
struct Panel {
    zone: ZoneTarget,
    details: Entity,
    label: Entity,
    toggle: Entity,
    busy: bool,
}

pub(super) fn sync(world: &mut World, root: Entity, state: &DetailOutputs, i18n: &I18n) {
    let allowed = world
        .get::<ZoneDetailBaseline>(state.owner)
        .is_some_and(|b| b.snapshot.caller_capabilities.allows(Permissions::ZONE_OVERLAY));
    if !eligible(state.host, allowed, state.enabled) {
        ds::set_flex_visible(world, root, false);
        if world.get::<Panel>(root).is_some() {
            ds::leave_dialog_subtree(world, root);
            world.entity_mut(root).despawn_children().remove::<Panel>();
        }
        return;
    }
    ds::set_flex_visible(world, root, true);
    if world.get::<Panel>(root).is_some() {
        return;
    }
    mount(world, root, state.target.clone(), i18n)
}

fn mount(world: &mut World, root: Entity, zone: ZoneTarget, i18n: &I18n) {
    let heading = node(world, root, "zone-detail-client-heading");
    let title = node(world, heading, "zone-detail-copy");
    text(world, title, i18n.t("receiver-title"), "zone-detail-name");
    let Some(toggle) = scene(world, heading, ds::switch(i18n.t("receiver-title"))) else {
        return;
    };
    world.entity_mut(toggle).insert(Name::new("local-audio-receiver"));
    let details = node(world, root, "zone-detail-client-heading");
    let address = node(world, details, "zone-detail-copy");
    let label = text(world, address, String::new(), "zone-detail-status");
    let icon = world.get_resource::<ResSvgIcons>().map(|icons| icons.icons.copy());
    let copy = world
        .spawn((
            ChildOf(details),
            ds::labelled_button(i18n.t("receiver-copy"), ButtonKind::Ghost, icon),
        ))
        .id();
    focus::set_flex(world, details, false, toggle);
    world.entity_mut(root).insert(Panel {
        zone,
        details,
        label,
        toggle,
        busy: false,
    });
    world
        .entity_mut(toggle)
        .observe(move |event: On<ValueChange<bool>>, mut commands: Commands| {
            let action = if event.value {
                ReceiverAction::Start
            } else {
                ReceiverAction::Stop
            };
            commands.queue(move |world: &mut World| send(world, root, action, false));
        });
    world
        .entity_mut(copy)
        .observe(move |_: On<TapActivate>, mut commands: Commands| {
            commands.queue(move |world: &mut World| send(world, root, ReceiverAction::Status, true));
        });
    send(world, root, ReceiverAction::Status, false);
}

fn copy_connection(world: &mut World, info: &LocalAudioReceiver) {
    let Ok(text) = serde_json::to_string(info) else { return };
    #[cfg(target_os = "android")]
    let copied = crate::ui::view::settings::copy_to_clipboard(&text);
    #[cfg(not(target_os = "android"))]
    let copied = world
        .get_resource_mut::<bevy::clipboard::Clipboard>()
        .is_some_and(|mut clipboard| clipboard.set_text(&text).is_ok());
    let i18n = world.resource::<I18n>();
    let toast = if copied {
        ShowToast::success(i18n.t("receiver-copied"))
    } else {
        ShowToast::warning(i18n.t("pairing-copy-error"))
    };
    world.trigger(toast);
}

fn eligible(host: bool, overlay: bool, enabled: bool) -> bool {
    enabled && (host || overlay)
}

fn send(world: &mut World, root: Entity, action: ReceiverAction, copy_requested: bool) {
    let Some(mut panel) = world.get_mut::<Panel>(root) else {
        return;
    };
    if panel.busy {
        return;
    }
    panel.busy = true;
    let zone_id = panel.zone.clone();
    let toggle = panel.toggle;
    ds::set_disabled(world, toggle, true);
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .local_audio_receiver(LocalAudioReceiverInvoke {
                target: zone_id,
                action,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(mut panel) = world.get_mut::<Panel>(root) else {
                return;
            };
            if panel.toggle != toggle {
                return;
            }
            panel.busy = false;
            let (label, details) = (panel.label, panel.details);
            let Ok(connection) = result else {
                ds::set_disabled(world, toggle, false);
                let message = world.resource::<I18n>().t("receiver-error");
                world.trigger(ShowToast::warning(message));
                return;
            };
            let active = connection.is_some();
            let address = connection.as_ref().map(|c| c.url.as_str()).unwrap_or_default();
            if copy_requested && let Some(info) = &connection {
                copy_connection(world, info);
            }
            let i18n = world.resource::<I18n>();
            if copy_requested && !active {
                world.trigger(ShowToast::warning(i18n.t("receiver-error")));
            }
            ds::set_disabled(world, toggle, false);
            ds::set_checked(world, toggle, active);
            set_text(world, label, address);
            focus::set_flex(world, details, active, toggle);
        });
        Ok(cq)
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::widget::zone_members::tests::{app, button, request, task};

    #[tokio::test]
    async fn local_audio_receiver_dialog_lifetime_is_independent_of_reception() {
        use bevy::input_focus::{FocusCause, InputFocus};
        let mut app = app();
        app.init_resource::<InputFocus>();
        let target = request().target;
        let i18n = app.world().resource::<I18n>().clone();
        let mut active = None;
        for action in [ReceiverAction::Start, ReceiverAction::Stop] {
            let root = app.world_mut().spawn(Node::default()).id();
            mount(app.world_mut(), root, target.clone(), &i18n);
            let toggle = app.world().get::<Panel>(root).unwrap().toggle;
            for expected in [ReceiverAction::Status, action] {
                if expected != ReceiverAction::Status {
                    app.world_mut().entity_mut(toggle).trigger(|source| ValueChange {
                        source,
                        value: action == ReceiverAction::Start,
                        is_final: true,
                    });
                    app.world_mut().flush();
                }
                let (run, mut rx) = task(&mut app);
                let Ivk::LocalAudioReceiver(reply, params) = rx.recv().await.unwrap() else {
                    panic!("expected receiver request")
                };
                assert_eq!(params.target, target);
                assert_eq!(params.action, expected);
                match expected {
                    ReceiverAction::Start => {
                        active = Some(LocalAudioReceiver {
                            target: target.clone(),
                            url: "http://127.0.0.1:4321/v1".into(),
                            token: "test".into(),
                        })
                    }
                    ReceiverAction::Stop => active = None,
                    ReceiverAction::Status => {}
                }
                reply.send(Ok(active.clone())).unwrap();
                run.await.unwrap().unwrap().apply(app.world_mut());
                app.world_mut().flush();
                assert_eq!(app.world().get::<Checked>(toggle).is_some(), active.is_some());
            }
            if active.is_some() {
                let entity = button(app.world_mut(), &i18n.t("receiver-copy"));
                app.world_mut()
                    .resource_mut::<InputFocus>()
                    .set(entity, FocusCause::Navigated);
                app.world_mut().trigger(TapActivate { entity });
                let (run, mut rx) = task(&mut app);
                let Ivk::LocalAudioReceiver(reply, params) = rx.recv().await.unwrap() else {
                    panic!("refresh before copying")
                };
                assert_eq!(params.action, ReceiverAction::Status);
                reply.send(Ok(None)).unwrap();
                run.await.unwrap().unwrap().apply(app.world_mut());
                assert!(app.world().get::<Checked>(toggle).is_none());
                assert_eq!(app.world().resource::<InputFocus>().get(), Some(toggle));
            }
            app.world_mut().entity_mut(root).despawn();
        }
    }
    #[test]
    fn local_audio_receiver_requires_host_or_overlay_permission() {
        assert!(super::eligible(true, false, true));
        assert!(super::eligible(false, true, true));
        assert!(!super::eligible(false, false, true));
        assert!(!super::eligible(false, true, false));
    }
}
