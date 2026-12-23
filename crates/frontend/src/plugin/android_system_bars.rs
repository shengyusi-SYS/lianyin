use ui_widget::{ThemeId, UiTheme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AndroidSystemBarProfile {
    pub use_dark_status_bar_icons: bool,
    pub use_dark_navigation_bar_icons: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AndroidSystemBarRequestState {
    Pending,
    Applied,
    Failed,
}

pub fn profile_for_theme(theme_id: ThemeId) -> AndroidSystemBarProfile {
    match theme_id {
        ThemeId::DarkFlat => AndroidSystemBarProfile {
            use_dark_status_bar_icons: false,
            use_dark_navigation_bar_icons: false,
        },
        ThemeId::LightFlat => AndroidSystemBarProfile {
            use_dark_status_bar_icons: true,
            use_dark_navigation_bar_icons: true,
        },
    }
}

/// The listening route follows its resolved local appearance; before mounting
/// it uses the dark scene fallback. Other routes keep the application theme.
pub fn effective_theme_for_route(theme_id: ThemeId, route_id: Option<&str>, player_theme: Option<ThemeId>) -> ThemeId {
    if route_id == Some(crate::router_setup::R_PLAYER) {
        player_theme.unwrap_or(ThemeId::DarkFlat)
    } else {
        theme_id
    }
}

pub fn should_sync_applied_theme(last_applied: Option<ThemeId>, theme: &UiTheme) -> bool {
    last_applied != Some(theme.id())
}

pub fn next_pending_theme(last_applied: Option<ThemeId>, theme: &UiTheme) -> Option<ThemeId> {
    should_sync_applied_theme(last_applied, theme).then_some(theme.id())
}

pub fn should_dispatch_pending_theme(pending: Option<ThemeId>, has_in_flight_request: bool, retry_ready: bool) -> bool {
    pending.is_some() && !has_in_flight_request && retry_ready
}

pub fn resolve_pending_theme_after_host_response(
    pending: Option<ThemeId>,
    requested_theme: ThemeId,
    request_state: AndroidSystemBarRequestState,
) -> Option<ThemeId> {
    match request_state {
        AndroidSystemBarRequestState::Pending => pending.or(Some(requested_theme)),
        AndroidSystemBarRequestState::Applied => pending.filter(|theme_id| *theme_id != requested_theme),
        AndroidSystemBarRequestState::Failed => pending.or(Some(requested_theme)),
    }
}

#[cfg(target_os = "android")]
mod android {
    use std::time::{Duration, Instant};

    use crate::router_setup::PageNavigationState;
    use anyhow::{Context, bail};
    use bevy::{
        app::{Plugin, Startup, Update},
        ecs::{
            resource::Resource,
            schedule::IntoScheduleConfigs,
            system::{Local, Res, ResMut},
        },
        log::{info, warn},
        prelude::App,
    };
    use jni::{jni_sig, jni_str, objects::JObject, vm::JavaVM};
    use ui_widget::{ThemeId, UiTheme};

    use super::{
        AndroidSystemBarRequestState, effective_theme_for_route, profile_for_theme,
        resolve_pending_theme_after_host_response, should_dispatch_pending_theme,
    };

    const HOST_REQUEST_PENDING: i32 = 0;
    const HOST_REQUEST_APPLIED: i32 = 1;
    const HOST_REQUEST_FAILED: i32 = 2;
    const RETRY_BACKOFF_BASE_MS: u64 = 500;
    const RETRY_BACKOFF_MAX_MS: u64 = 5_000;
    const HOST_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

    #[derive(Resource, Default)]
    struct LastAppliedSystemBarTheme(Option<ThemeId>);

    #[derive(Resource, Default)]
    struct PendingSystemBarTheme(Option<ThemeId>);

    #[derive(Clone, Copy)]
    struct InFlightSystemBarRequest {
        theme_id: ThemeId,
        request_id: i32,
        requested_at: Instant,
    }

    #[derive(Resource, Default)]
    struct InFlightSystemBarThemeRequest(Option<InFlightSystemBarRequest>);

    #[derive(Resource)]
    struct SystemBarRetryBackoff {
        next_attempt_at: Instant,
        consecutive_failures: u32,
    }

    impl Default for SystemBarRetryBackoff {
        fn default() -> Self {
            Self {
                next_attempt_at: Instant::now(),
                consecutive_failures: 0,
            }
        }
    }

    impl SystemBarRetryBackoff {
        fn reset(&mut self) {
            self.next_attempt_at = Instant::now();
            self.consecutive_failures = 0;
        }

        fn schedule_retry(&mut self) -> u64 {
            let multiplier = 1_u64 << self.consecutive_failures.min(3);
            let delay_ms = (RETRY_BACKOFF_BASE_MS * multiplier).min(RETRY_BACKOFF_MAX_MS);
            self.next_attempt_at = Instant::now() + Duration::from_millis(delay_ms);
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            delay_ms
        }
    }

    pub struct AndroidSystemBarsPlugin;

    impl Plugin for AndroidSystemBarsPlugin {
        fn build(&self, app: &mut App) {
            app.init_resource::<LastAppliedSystemBarTheme>()
                .init_resource::<PendingSystemBarTheme>()
                .init_resource::<InFlightSystemBarThemeRequest>()
                .init_resource::<SystemBarRetryBackoff>()
                .add_systems(Startup, queue_initial_system_bar_appearance)
                .add_systems(
                    Update,
                    (
                        queue_requested_system_bar_appearance,
                        request_pending_system_bar_appearance,
                        observe_in_flight_system_bar_request,
                    )
                        .chain(),
                );
        }
    }

    fn queue_initial_system_bar_appearance(
        theme: Res<UiTheme>,
        mut pending: ResMut<PendingSystemBarTheme>,
        mut retry_backoff: ResMut<SystemBarRetryBackoff>,
    ) {
        pending.0 = Some(theme.id());
        retry_backoff.reset();
    }

    fn queue_requested_system_bar_appearance(
        theme: Res<UiTheme>,
        router: Option<Res<PageNavigationState>>,
        appearances: bevy::prelude::Query<&crate::ui::view::player::PlayerAppearance>,
        mut last_requested: Local<Option<ThemeId>>,
        mut pending: ResMut<PendingSystemBarTheme>,
        mut retry_backoff: ResMut<SystemBarRetryBackoff>,
    ) {
        let frame = router.as_ref().and_then(|router| router.current());
        let route = frame.map(|frame| frame.route_id.as_str());
        let player_theme = frame
            .and_then(|frame| frame.instance())
            .and_then(|owner| appearances.get(owner).ok())
            .map(crate::ui::view::player::PlayerAppearance::system_bar_theme);
        let desired = effective_theme_for_route(theme.id(), route, player_theme);
        if *last_requested == Some(desired) {
            return;
        }
        *last_requested = Some(desired);
        // Keep the latest desire even if it matches last_applied: an older
        // in-flight request may still change the host before its reply arrives.
        pending.0 = Some(desired);
        retry_backoff.reset();
    }

    fn request_pending_system_bar_appearance(
        pending: Res<PendingSystemBarTheme>,
        mut in_flight: ResMut<InFlightSystemBarThemeRequest>,
        mut retry_backoff: ResMut<SystemBarRetryBackoff>,
    ) {
        if !should_dispatch_pending_theme(
            pending.0,
            in_flight.0.is_some(),
            Instant::now() >= retry_backoff.next_attempt_at,
        ) {
            return;
        }

        let theme_id = pending.0.expect("pending theme must exist before dispatch");

        match request_theme_to_android_host(theme_id) {
            Ok(request_id) => {
                in_flight.0 = Some(InFlightSystemBarRequest {
                    theme_id,
                    request_id,
                    requested_at: Instant::now(),
                });
            }
            Err(err) => {
                let delay_ms = retry_backoff.schedule_retry();
                warn!(error = %err, ?theme_id, retry_delay_ms = delay_ms, "android_system_bars: failed to request system bar appearance");
            }
        }
    }

    fn observe_in_flight_system_bar_request(
        mut last_applied: ResMut<LastAppliedSystemBarTheme>,
        mut pending: ResMut<PendingSystemBarTheme>,
        mut in_flight: ResMut<InFlightSystemBarThemeRequest>,
        mut retry_backoff: ResMut<SystemBarRetryBackoff>,
    ) {
        let Some(request) = in_flight.0 else {
            return;
        };

        if request.requested_at.elapsed() > HOST_REQUEST_TIMEOUT {
            let delay_ms = retry_backoff.schedule_retry();
            pending.0 = Some(pending.0.unwrap_or(request.theme_id));
            in_flight.0 = None;
            warn!(?request.theme_id, request_id = request.request_id, retry_delay_ms = delay_ms, "android_system_bars: system bar request timed out waiting for host completion");
            return;
        }

        let request_state = match query_system_bar_request_state(request.request_id) {
            Ok(request_state) => request_state,
            Err(err) => {
                pending.0 = Some(pending.0.unwrap_or(request.theme_id));
                in_flight.0 = None;
                let delay_ms = retry_backoff.schedule_retry();
                warn!(error = %err, ?request.theme_id, request_id = request.request_id, retry_delay_ms = delay_ms, "android_system_bars: failed to query system bar request state");
                return;
            }
        };

        if request_state == AndroidSystemBarRequestState::Pending {
            return;
        }

        pending.0 = resolve_pending_theme_after_host_response(pending.0, request.theme_id, request_state);
        in_flight.0 = None;

        match request_state {
            AndroidSystemBarRequestState::Applied => {
                last_applied.0 = Some(request.theme_id);
                retry_backoff.reset();
                info!(?request.theme_id, request_id = request.request_id, "android_system_bars: applied system bar appearance");
            }
            AndroidSystemBarRequestState::Failed => {
                let delay_ms = retry_backoff.schedule_retry();
                warn!(?request.theme_id, request_id = request.request_id, retry_delay_ms = delay_ms, "android_system_bars: host rejected system bar appearance request");
            }
            AndroidSystemBarRequestState::Pending => {}
        }
    }

    fn request_theme_to_android_host(theme_id: ThemeId) -> anyhow::Result<i32> {
        let profile = profile_for_theme(theme_id);
        let request_id = (|| {
            let android_app = bevy::android::ANDROID_APP.get().context("no android app")?;
            let vm = unsafe { JavaVM::from_raw(android_app.vm_as_ptr() as *mut _) };

            let request_id = vm.attach_current_thread(|env| -> jni::errors::Result<i32> {
                let activity = unsafe { JObject::from_raw(env, android_app.activity_as_ptr() as jni::sys::jobject) };
                env.call_method(
                    &activity,
                    jni_str!("requestSystemBarAppearance"),
                    jni_sig!((use_dark_status_bar_icons: boolean, use_dark_navigation_bar_icons: boolean) -> int),
                    &[
                        profile.use_dark_status_bar_icons.into(),
                        profile.use_dark_navigation_bar_icons.into(),
                    ],
                )?
                .i()
            })?;

            Ok::<i32, anyhow::Error>(request_id)
        })()?;

        Ok(request_id)
    }

    fn query_system_bar_request_state(request_id: i32) -> anyhow::Result<AndroidSystemBarRequestState> {
        let host_state = (|| {
            let android_app = bevy::android::ANDROID_APP.get().context("no android app")?;
            let vm = unsafe { JavaVM::from_raw(android_app.vm_as_ptr() as *mut _) };

            let host_state = vm.attach_current_thread(|env| -> jni::errors::Result<i32> {
                let activity = unsafe { JObject::from_raw(env, android_app.activity_as_ptr() as jni::sys::jobject) };
                env.call_method(
                    &activity,
                    jni_str!("getSystemBarAppearanceRequestState"),
                    jni_sig!((request_id: int) -> int),
                    &[request_id.into()],
                )?
                .i()
            })?;

            Ok::<i32, anyhow::Error>(host_state)
        })()?;

        match host_state {
            HOST_REQUEST_PENDING => Ok(AndroidSystemBarRequestState::Pending),
            HOST_REQUEST_APPLIED => Ok(AndroidSystemBarRequestState::Applied),
            HOST_REQUEST_FAILED => Ok(AndroidSystemBarRequestState::Failed),
            unexpected => bail!("unexpected host request state: {unexpected}"),
        }
    }
}

#[cfg(target_os = "android")]
pub use android::AndroidSystemBarsPlugin;

#[cfg(test)]
mod tests {
    use super::{
        AndroidSystemBarRequestState, next_pending_theme, profile_for_theme, resolve_pending_theme_after_host_response,
        should_dispatch_pending_theme, should_sync_applied_theme,
    };
    use ui_widget::{ThemeId, UiTheme};

    #[test]
    fn unmounted_listening_route_uses_dark_fallback_and_restores_theme() {
        for theme in [ThemeId::LightFlat, ThemeId::DarkFlat] {
            let listening = super::effective_theme_for_route(theme, Some(crate::router_setup::R_PLAYER), None);
            assert!(!profile_for_theme(listening).use_dark_status_bar_icons);
            assert!(!profile_for_theme(listening).use_dark_navigation_bar_icons);
            assert_eq!(
                super::effective_theme_for_route(theme, Some(crate::router_setup::R_HOME), None),
                theme
            );
        }
    }

    #[test]
    fn android_system_bar_dark_theme_uses_light_icons() {
        assert!(!profile_for_theme(ThemeId::DarkFlat).use_dark_status_bar_icons);
        assert!(!profile_for_theme(ThemeId::DarkFlat).use_dark_navigation_bar_icons);
    }

    #[test]
    fn android_system_bar_light_theme_uses_dark_icons() {
        assert!(profile_for_theme(ThemeId::LightFlat).use_dark_status_bar_icons);
        assert!(profile_for_theme(ThemeId::LightFlat).use_dark_navigation_bar_icons);
    }

    #[test]
    fn android_system_bar_sync_requests_apply_for_initial_theme() {
        let theme = UiTheme::from_id(ThemeId::LightFlat);
        assert!(should_sync_applied_theme(None, &theme));
    }

    #[test]
    fn android_system_bar_sync_requests_apply_when_theme_changes() {
        let dark = UiTheme::from_id(ThemeId::DarkFlat);
        assert!(should_sync_applied_theme(Some(ThemeId::LightFlat), &dark));
        assert!(!should_sync_applied_theme(Some(ThemeId::DarkFlat), &dark));
    }

    #[test]
    fn android_system_bar_failed_host_response_keeps_theme_pending() {
        let light = UiTheme::from_id(ThemeId::LightFlat);
        let pending = next_pending_theme(None, &light);
        assert_eq!(
            resolve_pending_theme_after_host_response(
                pending,
                ThemeId::LightFlat,
                AndroidSystemBarRequestState::Failed,
            ),
            Some(ThemeId::LightFlat)
        );
    }

    #[test]
    fn android_system_bar_successful_host_response_clears_matching_pending_theme() {
        let pending = Some(ThemeId::DarkFlat);
        assert_eq!(
            resolve_pending_theme_after_host_response(
                pending,
                ThemeId::DarkFlat,
                AndroidSystemBarRequestState::Applied,
            ),
            None
        );
    }

    #[test]
    fn android_system_bar_successful_stale_host_response_keeps_newer_pending_theme() {
        let pending = Some(ThemeId::LightFlat);
        assert_eq!(
            resolve_pending_theme_after_host_response(
                pending,
                ThemeId::DarkFlat,
                AndroidSystemBarRequestState::Applied,
            ),
            Some(ThemeId::LightFlat)
        );
    }

    #[test]
    fn android_system_bar_request_waits_for_retry_window_and_no_inflight_request() {
        assert!(should_dispatch_pending_theme(Some(ThemeId::LightFlat), false, true));
        assert!(!should_dispatch_pending_theme(Some(ThemeId::LightFlat), true, true));
        assert!(!should_dispatch_pending_theme(Some(ThemeId::LightFlat), false, false));
        assert!(!should_dispatch_pending_theme(None, false, true));
    }
}
