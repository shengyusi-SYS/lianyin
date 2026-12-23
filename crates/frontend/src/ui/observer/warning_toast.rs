//! 后端 Warning Emit → toast 展示
//!
//! 监听 `WarningEvent`，使用 `I18n` 按 `i18n_key` + `args` 格式化消息，
//! 触发 `ShowToast::warning(...)` 交给 ui_widget Toast 控件渲染。

use bevy::ecs::{observer::On, system::Commands};
use bevy::prelude::*;
use fluent_bundle::{FluentArgs, FluentValue};
use ui_widget::controls::toast::{ShowToast, ToastContainer};

use crate::i18n::I18n;
use crate::ui::ui_event::WarningEvent;

const COMMERCIAL_ACTIVATION_INVALID: &str = "commercial-activation-invalid";

#[derive(Resource, Default)]
pub(super) struct StartupRevocationWarningDelivery {
    pending: bool,
    delivered: bool,
}

fn translated_warning(i18n: &I18n, key: &str, event_args: &std::collections::HashMap<String, String>) -> String {
    let mut args = FluentArgs::new();
    for (k, v) in event_args {
        args.set(k.clone(), FluentValue::from(v.clone()));
    }
    if event_args.is_empty() {
        i18n.t(key)
    } else {
        i18n.t_args(key, &args)
    }
}

fn trigger_warning(commands: &mut Commands, i18n: &I18n, key: &str, args: &std::collections::HashMap<String, String>) {
    let message = translated_warning(i18n, key, args);
    debug!(%key, %message, "warning toast");
    commands.trigger(ShowToast::warning(message).duration_ms(5000));
}

pub(super) fn on_warning_event(
    event: On<WarningEvent>,
    mut commands: Commands,
    i18n: Res<I18n>,
    mut startup_revocation: ResMut<StartupRevocationWarningDelivery>,
) {
    if event.i18n_key == COMMERCIAL_ACTIVATION_INVALID {
        if !startup_revocation.delivered {
            startup_revocation.pending = true;
        }
        return;
    }

    trigger_warning(&mut commands, &i18n, &event.i18n_key, &event.args);
}

pub(super) fn flush_startup_revocation_warning(
    startup_revocation: Option<ResMut<StartupRevocationWarningDelivery>>,
    containers: Query<Entity, With<ToastContainer>>,
    i18n: Option<Res<I18n>>,
    mut commands: Commands,
) {
    let Some(mut startup_revocation) = startup_revocation else {
        return;
    };
    if !startup_revocation.pending || startup_revocation.delivered {
        return;
    }

    if containers.single().is_err() {
        return;
    }

    let Some(i18n) = i18n else {
        return;
    };
    let message = i18n.t(COMMERCIAL_ACTIVATION_INVALID);
    debug!(key = COMMERCIAL_ACTIVATION_INVALID, %message, "warning toast");
    startup_revocation.pending = false;
    startup_revocation.delivered = true;
    commands.trigger(ShowToast::warning(message).duration_ms(5000));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ui_widget::controls::toast::{ToastContainer, ToastLevel, ToastPlugin};

    use crate::i18n::build_i18n;
    use crate::ui::observer::ObserverPlugin;

    #[derive(Resource, Default)]
    struct CapturedToasts(Vec<(ToastLevel, String, u64)>);

    fn warning(key: &str) -> WarningEvent {
        WarningEvent {
            i18n_key: key.to_string(),
            args: Default::default(),
        }
    }

    fn warning_app() -> App {
        let mut app = App::new();
        app.insert_resource(build_i18n("en"))
            .init_resource::<CapturedToasts>()
            .add_plugins(ObserverPlugin)
            .add_observer(|event: On<ShowToast>, mut captured: ResMut<CapturedToasts>| {
                captured
                    .0
                    .push((event.level.clone(), event.message.clone(), event.duration_ms));
            });
        app
    }

    fn warning_app_with_real_toast_consumer() -> App {
        let mut app = App::new();
        app.insert_resource(build_i18n("en"))
            .init_resource::<Time>()
            .add_plugins((ObserverPlugin, ToastPlugin));
        app.update();
        app
    }

    fn single_toast_container(app: &mut App) -> Entity {
        let world = app.world_mut();
        let mut containers = world.query_filtered::<Entity, With<ToastContainer>>();
        containers.single(world).expect("exactly one toast container")
    }

    #[test]
    fn commercial_activation_invalid_warning_waits_for_toast_container() {
        let mut app = warning_app();

        app.world_mut().trigger(warning(COMMERCIAL_ACTIVATION_INVALID));
        assert!(app.world().resource::<CapturedToasts>().0.is_empty());

        app.world_mut().spawn(ToastContainer);
        app.update();

        assert_eq!(
            app.world().resource::<CapturedToasts>().0,
            vec![(
                ToastLevel::Warning,
                "Your activation is no longer valid. Please activate again.".to_string(),
                5000,
            )]
        );
    }

    #[test]
    fn commercial_activation_invalid_warning_is_once_per_process() {
        let mut app = warning_app_with_real_toast_consumer();
        let initial_container = single_toast_container(&mut app);

        app.world_mut().trigger(warning(COMMERCIAL_ACTIVATION_INVALID));
        app.world_mut().trigger(warning(COMMERCIAL_ACTIVATION_INVALID));
        let transient_duplicate = app.world_mut().spawn(ToastContainer).id();
        app.update();

        app.world_mut().despawn(initial_container);
        app.world_mut().despawn(transient_duplicate);
        let replacement = app.world_mut().spawn(ToastContainer).id();
        app.update();

        let children = app
            .world()
            .get::<Children>(replacement)
            .expect("replacement toast container children");
        assert_eq!(children.len(), 1);

        app.world_mut().despawn(replacement);
        let post_delivery_replacement = app.world_mut().spawn(ToastContainer).id();
        app.world_mut().trigger(warning(COMMERCIAL_ACTIVATION_INVALID));
        app.update();

        assert!(app.world().get::<Children>(post_delivery_replacement).is_none());
    }

    #[test]
    fn ordinary_warning_does_not_use_commercial_delivery_state() {
        let mut app = warning_app();

        app.world_mut().trigger(warning(COMMERCIAL_ACTIVATION_INVALID));
        app.world_mut().trigger(warning("settings-commercial-action-failed"));
        app.update();

        let expected_message = build_i18n("en").t("settings-commercial-action-failed");
        assert_eq!(
            app.world().resource::<CapturedToasts>().0,
            vec![(ToastLevel::Warning, expected_message, 5000)]
        );

        app.world_mut().spawn(ToastContainer);
        app.update();
        assert_eq!(app.world().resource::<CapturedToasts>().0.len(), 2);
    }
}
