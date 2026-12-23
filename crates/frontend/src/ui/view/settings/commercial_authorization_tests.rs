use lianyin_share::structs::commercial_authorization::{
    CommercialAccessView, CommercialAuthorizationMutationOutcome, CommercialAuthorizationView,
    CommercialCurrentLoginState, CommercialDeviceQuotaView, CommercialLoginRefreshOutcome, CommercialLoginStartOutcome,
    CommercialPageKind, CommercialPrimaryAction, CommercialSessionView, CommercialTierView,
};

use super::commercial_authorization::{
    ActiveCommercialAuthorizationTarget, CommercialAuthorizationCompletionDisposition,
    CommercialAuthorizationReloadMode, CommercialAuthorizationRequestToken, CommercialAuthorizationSurface,
    CommercialAuthorizationUiEpoch, CommercialAuthorizationUiPhase, CommercialAuthorizationUiState,
    CommercialLoginFailureKind, CommercialQuotaPresentation, CommercialUiAction, ReloadCommercialAuthorization,
    commercial_authorization_footer_note_keys, commercial_authorization_presentation,
    commercial_authorization_reload_mode, finish_commercial_action, finish_commercial_reload,
    render_commercial_authorization_content,
};
use crate::router_setup::TestNavigationPlugin;
use crate::ui::viewport::ViewportPlugin;
use bevy::asset::{AssetApp, AssetPlugin};
use bevy::prelude::*;
use bevy::state::app::StatesPlugin;
use bevy::ui::OverflowAxis;
use bevy::ui_widgets::Scrollbar;
use bevy_resvg::prelude::{SvgAsset, SvgPlugin};

use crate::{
    i18n::build_i18n,
    lifecycle::{GuiLifecycleState, SetupPhaseResource},
    plugin::svg_icon::{Icons, ResSvgIcons},
    ui::ui_event::WarningEvent,
    ui::view::post_activation_guide::{PostActivationGuidePlugin, spawn_authorization_page_for_test},
};

const NOW: u64 = 1_800_000_000;

fn epoch() -> CommercialAuthorizationUiEpoch {
    epoch_generation(1)
}

fn epoch_generation(generation: u64) -> CommercialAuthorizationUiEpoch {
    CommercialAuthorizationUiEpoch {
        owner: Entity::PLACEHOLDER,
        generation,
        surface: CommercialAuthorizationSurface::Settings,
    }
}

#[derive(Resource, Default)]
struct CommercialAuthorizationWarningCount(usize);

fn commercial_authorization_render_test_app(
    initial: CommercialAuthorizationView,
) -> (App, Entity, CommercialAuthorizationUiEpoch) {
    commercial_authorization_render_test_app_for_surface(initial, CommercialAuthorizationSurface::Settings)
}

fn commercial_authorization_render_test_app_for_surface(
    initial: CommercialAuthorizationView,
    surface: CommercialAuthorizationSurface,
) -> (App, Entity, CommercialAuthorizationUiEpoch) {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), SvgPlugin, ViewportPlugin));
    app.init_resource::<Assets<Image>>();
    app.init_asset::<SvgAsset>();
    app.insert_resource(build_i18n("en"));
    let asset_server = app.world().resource::<AssetServer>().clone();
    app.insert_resource(ResSvgIcons {
        icons: Icons::new(asset_server),
    });
    let owner = app.world_mut().spawn_empty().id();
    let mut target = ActiveCommercialAuthorizationTarget::default();
    let epoch = target.activate(owner, surface);
    let mut state = CommercialAuthorizationUiState::default();
    state.apply_emit(initial);
    app.insert_resource(target)
        .insert_resource(state)
        .init_resource::<CommercialAuthorizationWarningCount>()
        .add_observer(
            |_: On<WarningEvent>, mut count: ResMut<CommercialAuthorizationWarningCount>| {
                count.0 += 1;
            },
        );
    (app, owner, epoch)
}

#[test]
fn commercial_authorization_onboarding_shows_only_the_sign_in_and_activate_action_before_login() {
    let signed_out = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        CommercialTierView::None,
        false,
        None,
        CommercialPrimaryAction::SignIn,
    );
    let (mut app, owner, _) =
        commercial_authorization_render_test_app_for_surface(signed_out, CommercialAuthorizationSurface::Onboarding);
    render_commercial_authorization_content(app.world_mut());

    let world = app.world_mut();
    let labels: Vec<_> = world
        .query::<&Children>()
        .query(world)
        .iter_descendants::<Children>(owner)
        .filter_map(|entity| world.get::<Text>(entity).map(|text| text.0.as_str()))
        .collect();
    assert_eq!(labels, ["Device activation", "Sign in and activate"]);
}

#[test]
fn commercial_authorization_onboarding_surface_is_bare_and_has_no_inner_scroll() {
    let initial = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let (mut onboarding, onboarding_owner, _) = commercial_authorization_render_test_app_for_surface(
        initial.clone(),
        CommercialAuthorizationSurface::Onboarding,
    );
    render_commercial_authorization_content(onboarding.world_mut());
    let onboarding_descendants = onboarding
        .world_mut()
        .query::<&Children>()
        .query(onboarding.world())
        .iter_descendants::<Children>(onboarding_owner)
        .collect::<Vec<_>>();
    assert_eq!(
        onboarding_descendants
            .iter()
            .filter(|entity| onboarding.world().get::<Scrollbar>(**entity).is_some())
            .count(),
        0
    );
    assert!(onboarding_descendants.iter().all(|entity| {
        onboarding
            .world()
            .get::<Node>(*entity)
            .is_none_or(|node| node.overflow.y != OverflowAxis::Scroll)
    }));
    let surface = onboarding_descendants
        .iter()
        .find(|entity| {
            onboarding
                .world()
                .get::<Name>(**entity)
                .is_some_and(|name| name.as_str() == "commercial_authorization_surface")
        })
        .copied()
        .expect("onboarding commercial surface");
    let surface_node = onboarding.world().get::<Node>(surface).expect("surface node");
    assert_eq!(surface_node.border.left, Val::Px(0.0));
    assert_eq!(surface_node.border_radius.top_left, CornerRadius::ZERO);

    let (mut settings, settings_owner, _) =
        commercial_authorization_render_test_app_for_surface(initial, CommercialAuthorizationSurface::Settings);
    render_commercial_authorization_content(settings.world_mut());
    let settings_descendants = settings
        .world_mut()
        .query::<&Children>()
        .query(settings.world())
        .iter_descendants::<Children>(settings_owner)
        .collect::<Vec<_>>();

    let surface = settings_descendants
        .iter()
        .find(|entity| {
            settings
                .world()
                .get::<Name>(**entity)
                .is_some_and(|name| name.as_str() == "commercial_authorization_surface")
        })
        .copied()
        .expect("settings commercial surface");
    let surface_node = settings.world().get::<Node>(surface).expect("surface node");
    assert_eq!(surface_node.border.left, Val::Px(0.0));
    assert_eq!(surface_node.border_radius, BorderRadius::all(Val::Px(14.0)));
    let scroll_root = settings_descendants
        .iter()
        .find(|entity| {
            settings
                .world()
                .get::<Name>(**entity)
                .is_some_and(|name| name.as_str() == "settings_commercial_authorization")
        })
        .copied()
        .expect("settings scroll root");
    let scroll_node = settings.world().get::<Node>(scroll_root).expect("scroll node");
    assert_eq!(scroll_node.overflow.x, OverflowAxis::Hidden);
    assert_eq!(scroll_node.overflow.y, OverflowAxis::Scroll);
}

#[test]
fn post_activation_guide_keeps_device_section_on_activation() {
    let initial = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        CommercialTierView::None,
        false,
        None,
        CommercialPrimaryAction::SignIn,
    );
    let (mut app, _, _) =
        commercial_authorization_render_test_app_for_surface(initial, CommercialAuthorizationSurface::Onboarding);
    app.add_plugins((StatesPlugin, TestNavigationPlugin::default()))
        .init_state::<GuiLifecycleState>()
        .insert_resource(SetupPhaseResource::default())
        .init_resource::<super::ActiveRemoteClientsHost>()
        .add_plugins(PostActivationGuidePlugin);
    let host = app.world_mut().spawn_empty().id();
    spawn_authorization_page_for_test(app.world_mut(), host);
    app.update();
    let find = |world: &mut World, name: &str| {
        world
            .query::<(Entity, &Name)>()
            .iter(world)
            .find_map(|(entity, candidate)| (candidate.as_str() == name).then_some(entity))
            .unwrap()
    };
    let remote = find(app.world_mut(), "post_activation_guide_devices");
    let activation = find(app.world_mut(), "post_activation_guide_local_activation");
    let text = commercial_authorization_rendered_text(app.world_mut(), remote);
    assert!(text.iter().any(|label| label == "Add device"));
    let qr = app
        .world()
        .resource::<crate::i18n::I18n>()
        .t("settings-network-device-qr-title");
    assert!(text.contains(&qr));
    assert_eq!(app.world().get::<Node>(activation).unwrap().display, Display::Flex);

    advance_emit_and_render(
        &mut app,
        view(
            CommercialSessionView::SignedIn,
            CommercialAccessView::Active,
            CommercialTierView::Founder,
            true,
            Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
            CommercialPrimaryAction::OpenAccountCenter,
        ),
    );
    app.update();
    assert_eq!(find(app.world_mut(), "post_activation_guide_devices"), remote);
    assert_eq!(app.world().get::<Node>(activation).unwrap().display, Display::None);
    assert!(
        commercial_authorization_rendered_text(app.world_mut(), remote)
            .iter()
            .any(|label| label == "Pair devices")
    );
}

fn commercial_authorization_rendered_text(world: &mut World, owner: Entity) -> Vec<String> {
    let descendants = world
        .query::<&Children>()
        .query(world)
        .iter_descendants::<Children>(owner)
        .collect::<Vec<_>>();
    descendants
        .into_iter()
        .filter_map(|entity| world.get::<Text>(entity).map(|text| text.0.clone()))
        .collect()
}

fn advance_emit_and_render(app: &mut App, emitted: CommercialAuthorizationView) {
    app.world_mut()
        .resource_mut::<ActiveCommercialAuthorizationTarget>()
        .advance_for_emit();
    app.world_mut()
        .resource_mut::<CommercialAuthorizationUiState>()
        .apply_emit(emitted);
    render_commercial_authorization_content(app.world_mut());
}

#[test]
fn commercial_authorization_reload_wrapper_renders_stale_authority_cleanup_after_emit() {
    let emitted = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 2, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let stale = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::AvailableToEnable,
        CommercialTierView::Founder,
        false,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::EnableCurrent,
    );
    let (mut app, owner, request_epoch) = commercial_authorization_render_test_app(stale.clone());
    let token = app
        .world_mut()
        .resource_mut::<CommercialAuthorizationUiState>()
        .begin_reload(request_epoch)
        .expect("authority refresh starts");
    advance_emit_and_render(&mut app, emitted.clone());
    assert!(
        commercial_authorization_rendered_text(app.world_mut(), owner)
            .iter()
            .any(|text| text == "Verifying")
    );

    finish_commercial_reload(
        app.world_mut(),
        token,
        CommercialAuthorizationReloadMode::AuthorityRefresh,
        Ok((stale, CommercialCurrentLoginState::Idle)),
    );

    let state = app.world().resource::<CommercialAuthorizationUiState>();
    assert_eq!(state.view(), Some(&emitted));
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert!(!state.request_in_flight());
    assert_eq!(app.world().resource::<CommercialAuthorizationWarningCount>().0, 0);
    assert!(
        !commercial_authorization_rendered_text(app.world_mut(), owner)
            .iter()
            .any(|text| text == "Verifying")
    );
}

#[test]
fn commercial_authorization_action_wrapper_renders_stale_error_cleanup_after_emit() {
    let emitted = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 2, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let stale = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::AvailableToEnable,
        CommercialTierView::Founder,
        false,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::EnableCurrent,
    );
    let (mut app, owner, request_epoch) = commercial_authorization_render_test_app(stale);
    let token = app
        .world_mut()
        .resource_mut::<CommercialAuthorizationUiState>()
        .begin_action(request_epoch, Some(CommercialAuthorizationUiPhase::Verifying))
        .expect("mutation starts");
    advance_emit_and_render(&mut app, emitted.clone());
    assert!(
        commercial_authorization_rendered_text(app.world_mut(), owner)
            .iter()
            .any(|text| text == "Verifying")
    );

    finish_commercial_action(app.world_mut(), token, Err(anyhow::anyhow!("stale mutation failure")));

    let state = app.world().resource::<CommercialAuthorizationUiState>();
    assert_eq!(state.view(), Some(&emitted));
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert!(!state.request_in_flight());
    assert_eq!(app.world().resource::<CommercialAuthorizationWarningCount>().0, 0);
    assert!(
        !commercial_authorization_rendered_text(app.world_mut(), owner)
            .iter()
            .any(|text| text == "Verifying")
    );
}

#[test]
fn commercial_authorization_target_switch_invalidates_previous_generation() {
    let mut world = World::new();
    let settings = world.spawn_empty().id();
    let guide = world.spawn_empty().id();
    let mut target = ActiveCommercialAuthorizationTarget::default();

    let settings_epoch = target.activate(settings, CommercialAuthorizationSurface::Settings);
    assert!(target.matches(settings_epoch));

    let guide_epoch = target.activate(guide, CommercialAuthorizationSurface::Onboarding);
    assert!(!target.matches(settings_epoch));
    assert!(target.matches(guide_epoch));
    assert_eq!(target.active(), Some(guide_epoch));
}

#[test]
fn commercial_authorization_target_only_current_owner_can_deactivate() {
    let mut world = World::new();
    let settings = world.spawn_empty().id();
    let stale = world.spawn_empty().id();
    let mut target = ActiveCommercialAuthorizationTarget::default();
    target.activate(settings, CommercialAuthorizationSurface::Settings);

    assert!(!target.deactivate(stale));
    assert!(target.active().is_some());
    assert!(target.deactivate(settings));
    assert_eq!(target.active(), None);
}

#[test]
fn commercial_authorization_target_completion_uses_authoritative_access_projection() {
    let mut state = CommercialAuthorizationUiState::default();
    assert_eq!(state.access(), None);

    state.apply_emit(view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::AvailableToEnable,
        CommercialTierView::Founder,
        false,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::EnableCurrent,
    ));
    assert_eq!(state.access(), Some(CommercialAccessView::AvailableToEnable));

    state.apply_emit(view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 2, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    ));
    assert_eq!(state.access(), Some(CommercialAccessView::Active));
}

fn view(
    session: CommercialSessionView,
    access: CommercialAccessView,
    tier: CommercialTierView,
    current_device_enabled: bool,
    device_quota: Option<CommercialDeviceQuotaView>,
    primary_action: CommercialPrimaryAction,
) -> CommercialAuthorizationView {
    CommercialAuthorizationView {
        session,
        access,
        tier,
        trial_expires_at: None,
        current_device_enabled,
        device_quota,
        online_required_for_account_actions: true,
        has_local_account_scope: false,
        primary_action,
    }
}

#[test]
fn commercial_authorization_footer_notes_put_switch_reminder_after_online_note() {
    fn scoped_view(
        session: CommercialSessionView,
        access: CommercialAccessView,
        has_scope: bool,
    ) -> CommercialAuthorizationView {
        let mut view = view(
            session,
            access,
            CommercialTierView::None,
            false,
            None,
            CommercialPrimaryAction::SignIn,
        );
        view.has_local_account_scope = has_scope;
        view
    }

    let expected = [
        "settings-commercial-online-note",
        "settings-commercial-account-switch-reminder",
    ];
    let i18n = build_i18n("en");
    let (mut app, owner, _) = commercial_authorization_render_test_app(scoped_view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        true,
    ));
    render_commercial_authorization_content(app.world_mut());
    let labels = commercial_authorization_rendered_text(app.world_mut(), owner);
    let [online_note, switch_note] = expected.map(|key| {
        labels
            .iter()
            .position(|label| label == &i18n.t(key))
            .expect("account footer must render the note")
    });
    assert!(online_note < switch_note);

    for access in [CommercialAccessView::Active, CommercialAccessView::LocalOnly] {
        let scoped = scoped_view(CommercialSessionView::SignedOut, access, true);
        assert_eq!(
            commercial_authorization_footer_note_keys(&scoped, CommercialAuthorizationSurface::Settings),
            expected
        );
        assert_eq!(
            commercial_authorization_footer_note_keys(&scoped, CommercialAuthorizationSurface::Onboarding),
            ["settings-commercial-online-note"]
        );
    }

    assert_eq!(
        commercial_authorization_footer_note_keys(
            &scoped_view(CommercialSessionView::SignedOut, CommercialAccessView::LocalOnly, false,),
            CommercialAuthorizationSurface::Settings,
        ),
        ["settings-commercial-online-note"]
    );
    assert_eq!(
        commercial_authorization_footer_note_keys(
            &scoped_view(CommercialSessionView::SignedIn, CommercialAccessView::Active, true),
            CommercialAuthorizationSurface::Settings,
        ),
        ["settings-commercial-online-note"]
    );
}

#[test]
fn commercial_account_switch_reminder_locales_match_exact_contract() {
    fn value<'a>(source: &'a str, key: &str) -> &'a str {
        source
            .lines()
            .find_map(|line| line.strip_prefix(key).and_then(|line| line.strip_prefix(" = ")))
            .expect("locale key")
    }

    let zh_cn = include_str!("../../../../assets/locales/zh-CN/settings.ftl");
    let en = include_str!("../../../../assets/locales/en/settings.ftl");
    let key = "settings-commercial-account-switch-reminder";
    let zh_contract = "若切换登录账号，旧账号授权会被覆盖、旧账号设备额度不会释放";
    let en_contract = "If you switch accounts, the old account's authorization will be overwritten, and its device slot will not be released.";

    assert_eq!(value(zh_cn, key), zh_contract);
    assert_eq!(value(en, key), en_contract);
    assert!(!value(en, key).contains(zh_contract));
}

#[test]
fn commercial_account_switch_scope_does_not_add_another_login_action() {
    let mut scoped = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        CommercialTierView::None,
        false,
        None,
        CommercialPrimaryAction::SignIn,
    );
    scoped.has_local_account_scope = true;

    let presentation = commercial_authorization_presentation(&scoped, CommercialAuthorizationUiPhase::Stable, NOW);

    assert_eq!(presentation.primary_action, Some(CommercialUiAction::SignIn));
    assert_eq!(
        presentation.secondary_action,
        Some(CommercialUiAction::OpenPage(CommercialPageKind::Entitlements))
    );
}

#[test]
fn commercial_authorization_reload_modes_separate_cached_load_from_manual_authority_refresh() {
    assert_eq!(
        ReloadCommercialAuthorization::cached().mode,
        CommercialAuthorizationReloadMode::CachedProjection
    );
    assert_eq!(
        commercial_authorization_reload_mode(CommercialUiAction::Refresh),
        Some(CommercialAuthorizationReloadMode::AuthorityRefresh)
    );
    assert_eq!(
        commercial_authorization_reload_mode(CommercialUiAction::SignIn),
        None,
        "non-refresh actions must not trigger an authority reload"
    );
}

#[test]
fn startup_projection_seeds_settings_before_account_open_without_overwriting_newer_state() {
    let initial = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        CommercialTierView::None,
        false,
        None,
        CommercialPrimaryAction::SignIn,
    );
    let active = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );

    let mut state = CommercialAuthorizationUiState::default();
    state.seed_from_startup(initial.clone());
    assert_eq!(state.view(), Some(&initial));

    let mut state = CommercialAuthorizationUiState::default();
    state.begin_reload(epoch()).unwrap();
    state.seed_from_startup(initial.clone());
    assert!(state.view().is_none());

    state.apply_emit(active.clone());
    state.seed_from_startup(initial);
    assert_eq!(state.view(), Some(&active));
}

#[test]
fn commercial_authorization_signed_out_keeps_actions_closed_and_minimal() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedOut,
            CommercialAccessView::LocalOnly,
            CommercialTierView::None,
            false,
            None,
            CommercialPrimaryAction::SignIn,
        ),
        CommercialAuthorizationUiPhase::Stable,
        NOW,
    );

    assert_eq!(presentation.primary_action, Some(CommercialUiAction::SignIn));
    assert_eq!(
        presentation.secondary_action,
        Some(CommercialUiAction::OpenPage(CommercialPageKind::Entitlements))
    );
    assert_eq!(presentation.quota, CommercialQuotaPresentation::LoginRequired);
    assert!(!presentation.show_sign_out);
    assert!(!presentation.show_manage_quota);
    assert!(!presentation.show_refresh);
    assert!(presentation.secondary_action.is_some());
}

#[test]
fn commercial_authorization_signed_out_with_historical_quota_requires_login_to_query() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedOut,
            CommercialAccessView::Active,
            CommercialTierView::Founder,
            true,
            Some(CommercialDeviceQuotaView { active: 2, limit: 10 }),
            CommercialPrimaryAction::SignIn,
        ),
        CommercialAuthorizationUiPhase::Stable,
        NOW,
    );

    assert_eq!(presentation.quota, CommercialQuotaPresentation::LoginRequired);
    assert!(!presentation.show_manage_quota);
}

#[test]
fn commercial_authorization_epoch_rejects_late_reload_after_target_replacement() {
    let mut world = World::new();
    let old_owner = world.spawn_empty().id();
    let new_owner = world.spawn_empty().id();
    let mut target = ActiveCommercialAuthorizationTarget::default();
    let old_epoch = target.activate(old_owner, CommercialAuthorizationSurface::Settings);
    let mut state = CommercialAuthorizationUiState::default();
    let old_token = state.begin_reload(old_epoch).expect("old cached reload starts");

    assert!(target.deactivate(old_owner));
    state.reset_transient(false);
    let new_epoch = target.activate(new_owner, CommercialAuthorizationSurface::Onboarding);
    let new_token = state
        .begin_reload(new_epoch)
        .expect("replacement reload starts immediately");
    let colliding_old_token = CommercialAuthorizationRequestToken {
        request_id: new_token.request_id,
        ..old_token
    };
    let replacement = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );

    assert_eq!(
        state.finish_reload(colliding_old_token, Some(new_epoch), Ok(replacement)),
        CommercialAuthorizationCompletionDisposition::CleanedStale
    );
    assert_eq!(state.view(), None);
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
}

#[test]
fn commercial_authorization_emit_advances_epoch_and_rejects_older_completion() {
    let mut world = World::new();
    let owner = world.spawn_empty().id();
    let mut target = ActiveCommercialAuthorizationTarget::default();
    let request_epoch = target.activate(owner, CommercialAuthorizationSurface::Settings);
    let mut state = CommercialAuthorizationUiState::default();
    let token = state.begin_reload(request_epoch).expect("cached reload starts");
    let emitted = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::AvailableToEnable,
        CommercialTierView::Founder,
        false,
        Some(CommercialDeviceQuotaView { active: 0, limit: 10 }),
        CommercialPrimaryAction::EnableCurrent,
    );
    let stale = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        CommercialTierView::None,
        false,
        None,
        CommercialPrimaryAction::SignIn,
    );

    state.apply_emit(emitted.clone());
    let emitted_epoch = target.advance_for_emit().expect("active emit advances epoch");

    assert_ne!(emitted_epoch, request_epoch);
    assert_eq!(
        state.finish_reload(token, Some(emitted_epoch), Ok(stale)),
        CommercialAuthorizationCompletionDisposition::CleanedStale
    );
    assert_eq!(state.view(), Some(&emitted));
}

#[test]
fn commercial_authorization_signed_in_stable_keeps_both_actions_and_adds_refresh() {
    let mut trial = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Trial,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 3 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    trial.trial_expires_at = Some(NOW + 5 * 24 * 60 * 60);

    let presentation = commercial_authorization_presentation(&trial, CommercialAuthorizationUiPhase::Stable, NOW);

    assert_eq!(
        presentation.primary_action,
        Some(CommercialUiAction::OpenPage(CommercialPageKind::AccountCenter))
    );
    assert_eq!(
        presentation.secondary_action,
        Some(CommercialUiAction::OpenPage(CommercialPageKind::Entitlements))
    );
    assert!(presentation.show_refresh);
}

#[test]
fn commercial_authorization_no_entitlement_uses_backend_primary_action() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedIn,
            CommercialAccessView::LocalOnly,
            CommercialTierView::None,
            false,
            None,
            CommercialPrimaryAction::StartTrial,
        ),
        CommercialAuthorizationUiPhase::Stable,
        NOW,
    );

    assert_eq!(presentation.primary_action, Some(CommercialUiAction::StartTrial));
    assert_eq!(
        presentation.secondary_action,
        Some(CommercialUiAction::OpenPage(CommercialPageKind::Entitlements))
    );
    assert_eq!(presentation.quota, CommercialQuotaPresentation::NotSubscribed);
    assert!(presentation.show_sign_out);
    assert!(!presentation.show_manage_quota);
}

#[test]
fn commercial_authorization_founder_available_separates_activation_and_quota() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedIn,
            CommercialAccessView::AvailableToEnable,
            CommercialTierView::Founder,
            false,
            Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
            CommercialPrimaryAction::EnableCurrent,
        ),
        CommercialAuthorizationUiPhase::Stable,
        NOW,
    );

    assert_eq!(presentation.activation_key, "settings-commercial-activation-inactive");
    assert_eq!(
        presentation.quota,
        CommercialQuotaPresentation::Known { active: 1, limit: 10 }
    );
    assert_eq!(
        presentation.primary_action,
        Some(CommercialUiAction::EnableCurrentDevice)
    );
    assert_eq!(presentation.secondary_action, None);
    assert!(presentation.show_manage_quota);
}

#[test]
fn commercial_authorization_quota_full_has_manage_quota_without_enable() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedIn,
            CommercialAccessView::AvailableToEnable,
            CommercialTierView::Founder,
            false,
            Some(CommercialDeviceQuotaView { active: 10, limit: 10 }),
            CommercialPrimaryAction::None,
        ),
        CommercialAuthorizationUiPhase::Stable,
        NOW,
    );

    assert_eq!(presentation.badge_key, "settings-commercial-badge-quota-full");
    assert_eq!(presentation.primary_action, None);
    assert_eq!(presentation.secondary_action, None);
    assert!(presentation.show_manage_quota);
}

#[test]
fn commercial_authorization_trial_quota_full_has_only_manage_quota_action() {
    let mut trial = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::AvailableToEnable,
        CommercialTierView::Trial,
        false,
        Some(CommercialDeviceQuotaView { active: 3, limit: 3 }),
        CommercialPrimaryAction::None,
    );
    trial.trial_expires_at = Some(NOW + 4 * 24 * 60 * 60);

    let presentation = commercial_authorization_presentation(&trial, CommercialAuthorizationUiPhase::Stable, NOW);

    assert_eq!(presentation.primary_action, None);
    assert_eq!(presentation.secondary_action, None);
    assert!(presentation.show_manage_quota);
    assert_eq!(
        presentation.quota,
        CommercialQuotaPresentation::Known { active: 3, limit: 3 }
    );
    assert_eq!(presentation.trial_days_remaining, Some(4));
}

#[test]
fn commercial_authorization_founder_active_opens_account_center() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedIn,
            CommercialAccessView::Active,
            CommercialTierView::Founder,
            true,
            Some(CommercialDeviceQuotaView { active: 2, limit: 10 }),
            CommercialPrimaryAction::OpenAccountCenter,
        ),
        CommercialAuthorizationUiPhase::Stable,
        NOW,
    );

    assert_eq!(presentation.title_key, "settings-commercial-title-founder-active");
    assert_eq!(presentation.summary_key, "settings-commercial-summary-cross-device");
    assert_eq!(presentation.activation_key, "settings-commercial-activation-active");
    assert!(presentation.show_sign_out);
    assert_eq!(
        presentation.primary_action,
        Some(CommercialUiAction::OpenPage(CommercialPageKind::AccountCenter))
    );
}

#[test]
fn commercial_authorization_none_is_not_promoted_to_account_center() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedIn,
            CommercialAccessView::Active,
            CommercialTierView::Founder,
            true,
            Some(CommercialDeviceQuotaView { active: 2, limit: 10 }),
            CommercialPrimaryAction::None,
        ),
        CommercialAuthorizationUiPhase::Stable,
        NOW,
    );

    assert_eq!(presentation.primary_action, None);
}

#[test]
fn commercial_authorization_trial_active_shows_expiry_without_expired_state() {
    let mut trial = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Trial,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 3 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    trial.trial_expires_at = Some(NOW + 5 * 24 * 60 * 60);

    let presentation = commercial_authorization_presentation(&trial, CommercialAuthorizationUiPhase::Stable, NOW);

    assert_eq!(presentation.title_key, "settings-commercial-title-trial-active");
    assert_eq!(presentation.trial_days_remaining, Some(5));
    assert_eq!(
        presentation.primary_action,
        Some(CommercialUiAction::OpenPage(CommercialPageKind::AccountCenter))
    );
    assert_eq!(
        presentation.secondary_action,
        Some(CommercialUiAction::OpenPage(CommercialPageKind::Entitlements))
    );
}

#[test]
fn commercial_authorization_trial_available_shows_expiry_and_enable_action() {
    let mut trial = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::AvailableToEnable,
        CommercialTierView::Trial,
        false,
        Some(CommercialDeviceQuotaView { active: 1, limit: 3 }),
        CommercialPrimaryAction::EnableCurrent,
    );
    trial.trial_expires_at = Some(NOW + 3 * 24 * 60 * 60);

    let presentation = commercial_authorization_presentation(&trial, CommercialAuthorizationUiPhase::Stable, NOW);

    assert_eq!(presentation.badge_key, "settings-commercial-badge-trial-remaining");
    assert_eq!(presentation.trial_days_remaining, Some(3));
    assert_eq!(presentation.activation_key, "settings-commercial-activation-inactive");
    assert_eq!(
        presentation.primary_action,
        Some(CommercialUiAction::EnableCurrentDevice)
    );

    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    trial.trial_expires_at = Some(now + 3 * 24 * 60 * 60);
    let (mut app, owner, _) = commercial_authorization_render_test_app(trial);
    render_commercial_authorization_content(app.world_mut());
    let labels = commercial_authorization_rendered_text(app.world_mut(), owner);
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("days", 3);
    assert!(labels.contains(&build_i18n("en").t_args("settings-commercial-badge-trial-remaining", &args)));
}

#[test]
fn commercial_authorization_external_pending_is_local_and_reopenable() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedIn,
            CommercialAccessView::LocalOnly,
            CommercialTierView::None,
            false,
            None,
            CommercialPrimaryAction::OpenEntitlements,
        ),
        CommercialAuthorizationUiPhase::ExternalPending(CommercialPageKind::Entitlements),
        NOW,
    );

    assert_eq!(presentation.account_key, "settings-commercial-value-verifying");
    assert_eq!(presentation.tier_key, "settings-commercial-value-verifying");
    assert_eq!(presentation.activation_key, "settings-commercial-value-verifying");
    assert_eq!(presentation.quota, CommercialQuotaPresentation::Verifying);
    assert!(!presentation.show_sign_out);
    assert_eq!(presentation.primary_action, Some(CommercialUiAction::Refresh));
    assert_eq!(
        presentation.secondary_action,
        Some(CommercialUiAction::Reopen(CommercialPageKind::Entitlements))
    );
}

#[test]
fn commercial_authorization_action_set_has_no_store_specific_or_local_entitlement_deletion() {
    fn assert_allowed_page(page: CommercialPageKind) {
        match page {
            CommercialPageKind::AccountCenter => {}
            CommercialPageKind::Entitlements => {}
            CommercialPageKind::Devices => {}
            CommercialPageKind::AccountDeletion => {}
        }
    }

    fn assert_allowed_action(action: CommercialUiAction) {
        match action {
            CommercialUiAction::SignIn => {}
            CommercialUiAction::SignOut => {}
            CommercialUiAction::StartTrial => {}
            CommercialUiAction::EnableCurrentDevice => {}
            CommercialUiAction::OpenPage(page) => assert_allowed_page(page),
            CommercialUiAction::Refresh => {}
            CommercialUiAction::Reopen(page) => assert_allowed_page(page),
            CommercialUiAction::RefreshBrowserLogin => {}
            CommercialUiAction::ReopenBrowserLogin => {}
        }
    }

    let presentations = [
        commercial_authorization_presentation(
            &view(
                CommercialSessionView::SignedOut,
                CommercialAccessView::LocalOnly,
                CommercialTierView::None,
                false,
                None,
                CommercialPrimaryAction::SignIn,
            ),
            CommercialAuthorizationUiPhase::Stable,
            NOW,
        ),
        commercial_authorization_presentation(
            &view(
                CommercialSessionView::SignedIn,
                CommercialAccessView::LocalOnly,
                CommercialTierView::None,
                false,
                None,
                CommercialPrimaryAction::StartTrial,
            ),
            CommercialAuthorizationUiPhase::Stable,
            NOW,
        ),
        commercial_authorization_presentation(
            &view(
                CommercialSessionView::SignedIn,
                CommercialAccessView::AvailableToEnable,
                CommercialTierView::Founder,
                false,
                Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
                CommercialPrimaryAction::EnableCurrent,
            ),
            CommercialAuthorizationUiPhase::Stable,
            NOW,
        ),
        commercial_authorization_presentation(
            &view(
                CommercialSessionView::SignedIn,
                CommercialAccessView::Active,
                CommercialTierView::Founder,
                true,
                Some(CommercialDeviceQuotaView { active: 2, limit: 10 }),
                CommercialPrimaryAction::OpenAccountCenter,
            ),
            CommercialAuthorizationUiPhase::Stable,
            NOW,
        ),
        commercial_authorization_presentation(
            &view(
                CommercialSessionView::SignedIn,
                CommercialAccessView::LocalOnly,
                CommercialTierView::None,
                false,
                None,
                CommercialPrimaryAction::OpenEntitlements,
            ),
            CommercialAuthorizationUiPhase::ExternalPending(CommercialPageKind::Entitlements),
            NOW,
        ),
    ];

    let outputs = presentations.map(|presentation| (presentation.primary_action, presentation.secondary_action));
    assert_eq!(
        outputs,
        [
            (
                Some(CommercialUiAction::SignIn),
                Some(CommercialUiAction::OpenPage(CommercialPageKind::Entitlements)),
            ),
            (
                Some(CommercialUiAction::StartTrial),
                Some(CommercialUiAction::OpenPage(CommercialPageKind::Entitlements)),
            ),
            (Some(CommercialUiAction::EnableCurrentDevice), None),
            (
                Some(CommercialUiAction::OpenPage(CommercialPageKind::AccountCenter)),
                None,
            ),
            (
                Some(CommercialUiAction::Refresh),
                Some(CommercialUiAction::Reopen(CommercialPageKind::Entitlements)),
            ),
        ]
    );

    for (primary_action, secondary_action) in outputs {
        if let Some(action) = primary_action {
            assert_allowed_action(action);
        }
        if let Some(action) = secondary_action {
            assert_allowed_action(action);
        }
    }
}

#[test]
fn commercial_authorization_verifying_hides_sign_out() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedIn,
            CommercialAccessView::Active,
            CommercialTierView::Founder,
            true,
            Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
            CommercialPrimaryAction::None,
        ),
        CommercialAuthorizationUiPhase::Verifying,
        NOW,
    );

    assert!(!presentation.show_sign_out);
}

#[test]
fn commercial_authorization_in_flight_blocks_mutation_refresh_open_and_reopen() {
    let mut state = CommercialAuthorizationUiState::default();
    state.apply_emit(view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    ));

    let generation = state
        .begin_action(epoch(), Some(CommercialAuthorizationUiPhase::Verifying))
        .expect("first mutation starts");

    assert!(
        state
            .begin_action(epoch(), Some(CommercialAuthorizationUiPhase::Verifying))
            .is_none(),
        "duplicate mutation must not start"
    );
    assert!(state.begin_reload(epoch()).is_none(), "refresh must not overlap");
    assert!(
        state
            .begin_action(epoch(), Some(CommercialAuthorizationUiPhase::Verifying))
            .is_none(),
        "open page must not overlap"
    );
    assert!(state.begin_action(epoch(), None).is_none(), "reopen must not overlap");

    assert_eq!(
        state.complete_action(generation, Some(epoch())),
        CommercialAuthorizationCompletionDisposition::Applied
    );
    assert!(!state.request_in_flight());
    assert!(state.begin_reload(epoch()).is_some(), "completion reopens the gate");
}

#[test]
fn commercial_authorization_conflict_refreshed_updates_view_and_requests_explicit_retry() {
    let refreshed = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::AvailableToEnable,
        CommercialTierView::Founder,
        false,
        Some(CommercialDeviceQuotaView { active: 0, limit: 10 }),
        CommercialPrimaryAction::EnableCurrent,
    );
    let mut state = CommercialAuthorizationUiState::default();
    let token = state
        .begin_action(epoch(), Some(CommercialAuthorizationUiPhase::Verifying))
        .expect("activation starts");

    let feedback = state.finish_mutation_outcome(
        token,
        Some(epoch()),
        CommercialAuthorizationMutationOutcome::ConflictRefreshed {
            authorization: refreshed.clone(),
        },
    );

    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(state.view(), Some(&refreshed));
    assert_eq!(state.access(), Some(CommercialAccessView::AvailableToEnable));
    assert_eq!(feedback.feedback, Some("settings-commercial-state-refreshed-retry"));
}

#[test]
fn commercial_authorization_conflict_emit_before_outcome_preserves_retry_feedback() {
    let initial = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let refreshed = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::AvailableToEnable,
        CommercialTierView::Founder,
        false,
        Some(CommercialDeviceQuotaView { active: 0, limit: 10 }),
        CommercialPrimaryAction::EnableCurrent,
    );
    let different = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        CommercialTierView::None,
        false,
        None,
        CommercialPrimaryAction::SignIn,
    );

    let mut state = CommercialAuthorizationUiState::default();
    state.apply_emit(initial.clone());
    let token = state
        .begin_action(epoch(), Some(CommercialAuthorizationUiPhase::Verifying))
        .expect("activation starts");
    state.apply_emit(refreshed.clone());

    let feedback = state.finish_mutation_outcome(
        token,
        Some(epoch_generation(2)),
        CommercialAuthorizationMutationOutcome::ConflictRefreshed {
            authorization: refreshed.clone(),
        },
    );

    assert_eq!(feedback.feedback, Some("settings-commercial-state-refreshed-retry"));
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(state.view(), Some(&refreshed));
    assert!(!state.request_in_flight());

    let mut mismatched_state = CommercialAuthorizationUiState::default();
    mismatched_state.apply_emit(initial);
    let mismatched_token = mismatched_state
        .begin_action(epoch(), Some(CommercialAuthorizationUiPhase::Verifying))
        .expect("activation starts");
    mismatched_state.apply_emit(refreshed.clone());

    let mismatched_feedback = mismatched_state.finish_mutation_outcome(
        mismatched_token,
        Some(epoch_generation(2)),
        CommercialAuthorizationMutationOutcome::ConflictRefreshed {
            authorization: different,
        },
    );

    assert_eq!(
        mismatched_feedback.disposition,
        CommercialAuthorizationCompletionDisposition::CleanedStale
    );
    assert_eq!(mismatched_feedback.feedback, None);
    assert_eq!(mismatched_state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(mismatched_state.view(), Some(&refreshed));
    assert!(!mismatched_state.request_in_flight());
}

#[test]
fn commercial_authorization_reload_with_cached_view_verifies_then_recovers_after_failure() {
    let cached = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let mut state = CommercialAuthorizationUiState::default();
    state.apply_emit(cached.clone());

    let generation = state.begin_reload(epoch()).expect("reload starts");
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Verifying);

    assert_eq!(
        state.finish_reload(generation, Some(epoch()), Err(())),
        CommercialAuthorizationCompletionDisposition::Applied
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(state.view(), Some(&cached));
    assert!(!state.request_in_flight());
}

#[test]
fn commercial_authorization_reload_completion_applies_current_result_and_clears_in_flight() {
    let initial = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        CommercialTierView::None,
        false,
        None,
        CommercialPrimaryAction::SignIn,
    );
    let refreshed = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let mut state = CommercialAuthorizationUiState::default();

    let initial_token = state.begin_reload(epoch()).expect("initial load starts");
    assert_eq!(
        state.finish_reload(initial_token, Some(epoch()), Ok(initial)),
        CommercialAuthorizationCompletionDisposition::Applied
    );
    assert!(!state.request_in_flight());

    let refresh_token = state.begin_reload(epoch()).expect("refresh starts");
    assert_eq!(
        state.finish_reload(refresh_token, Some(epoch()), Ok(refreshed.clone())),
        CommercialAuthorizationCompletionDisposition::Applied
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(state.view(), Some(&refreshed));
    assert!(!state.request_in_flight());
}

#[test]
fn commercial_authorization_emit_keeps_request_gate_until_stale_completion() {
    let initial = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let emitted = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::AvailableToEnable,
        CommercialTierView::Founder,
        false,
        Some(CommercialDeviceQuotaView { active: 0, limit: 10 }),
        CommercialPrimaryAction::EnableCurrent,
    );
    let mut state = CommercialAuthorizationUiState::default();
    state.apply_emit(initial);

    let stale_token = state
        .begin_action(epoch(), Some(CommercialAuthorizationUiPhase::Verifying))
        .expect("action starts");
    state.apply_emit(emitted.clone());

    assert!(state.request_in_flight());
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Verifying);
    assert_eq!(state.view(), Some(&emitted));
    assert!(
        state
            .begin_action(epoch(), Some(CommercialAuthorizationUiPhase::Verifying))
            .is_none(),
        "emit must not reopen the mutation gate"
    );
    assert!(
        state.begin_reload(epoch()).is_none(),
        "emit must not reopen the refresh gate"
    );

    assert_eq!(
        state.complete_action(stale_token, Some(epoch_generation(2))),
        CommercialAuthorizationCompletionDisposition::CleanedStale
    );
    assert!(!state.request_in_flight());
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(state.view(), Some(&emitted));
}

#[test]
fn commercial_authorization_signed_out_active_founder_explains_activation_is_unchanged() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedOut,
            CommercialAccessView::Active,
            CommercialTierView::Founder,
            true,
            Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
            CommercialPrimaryAction::SignIn,
        ),
        CommercialAuthorizationUiPhase::Stable,
        NOW,
    );

    assert_eq!(
        presentation.account_key,
        "settings-commercial-account-signed-out-active"
    );
}

#[test]
fn commercial_authorization_signed_out_active_trial_explains_activation_is_unchanged() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedOut,
            CommercialAccessView::Active,
            CommercialTierView::Trial,
            true,
            Some(CommercialDeviceQuotaView { active: 1, limit: 3 }),
            CommercialPrimaryAction::SignIn,
        ),
        CommercialAuthorizationUiPhase::Stable,
        NOW,
    );

    assert_eq!(
        presentation.account_key,
        "settings-commercial-account-signed-out-active"
    );
}

#[test]
fn commercial_authorization_signed_out_inactive_keeps_plain_signed_out() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedOut,
            CommercialAccessView::Active,
            CommercialTierView::Founder,
            false,
            Some(CommercialDeviceQuotaView { active: 0, limit: 10 }),
            CommercialPrimaryAction::SignIn,
        ),
        CommercialAuthorizationUiPhase::Stable,
        NOW,
    );

    assert_eq!(presentation.account_key, "settings-commercial-account-signed-out");
}

#[test]
fn commercial_authorization_login_pending_exposes_refresh_and_reopen() {
    let presentation = commercial_authorization_presentation(
        &view(
            CommercialSessionView::SignedOut,
            CommercialAccessView::LocalOnly,
            CommercialTierView::None,
            false,
            None,
            CommercialPrimaryAction::SignIn,
        ),
        CommercialAuthorizationUiPhase::LoginPending,
        NOW,
    );

    assert_eq!(presentation.title_key, "settings-commercial-title-login-pending");
    assert_eq!(presentation.badge_key, "settings-commercial-badge-login-pending");
    assert_eq!(presentation.summary_key, "settings-commercial-summary-login-pending");
    assert_eq!(presentation.account_key, "settings-commercial-value-verifying");
    assert_eq!(presentation.tier_key, "settings-commercial-value-verifying");
    assert_eq!(presentation.activation_key, "settings-commercial-value-verifying");
    assert_eq!(presentation.quota, CommercialQuotaPresentation::Verifying);
    assert_eq!(
        presentation.primary_action,
        Some(CommercialUiAction::RefreshBrowserLogin)
    );
    assert_eq!(
        presentation.secondary_action,
        Some(CommercialUiAction::ReopenBrowserLogin)
    );
    assert!(!presentation.show_refresh);
    assert!(!presentation.show_sign_out);
    assert!(!presentation.show_manage_quota);
}

#[test]
fn commercial_authorization_login_activation_failure_survives_paired_emit() {
    let authorization = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::AvailableToEnable,
        CommercialTierView::Founder,
        false,
        Some(CommercialDeviceQuotaView { active: 0, limit: 10 }),
        CommercialPrimaryAction::EnableCurrent,
    );
    let mut state = CommercialAuthorizationUiState::default();
    let token = state.begin_login(epoch()).expect("login starts");
    state.apply_emit(authorization.clone());

    let completion = state.finish_login_start(
        token,
        Some(epoch_generation(2)),
        Ok(CommercialLoginStartOutcome::ActivationFailed {
            authorization: authorization.clone(),
        }),
    );

    assert_eq!(completion.feedback, Some("settings-commercial-login-activation-failed"));
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(state.view(), Some(&authorization));
}

#[test]
fn commercial_authorization_login_start_stays_pending_until_blocking_outcome() {
    let mut state = CommercialAuthorizationUiState::default();
    let token = state.begin_login(epoch()).expect("login starts");

    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::LoginPending);
    assert!(state.request_in_flight());
    assert!(
        !state
            .finish_login_start(
                token,
                Some(epoch()),
                Ok(CommercialLoginStartOutcome::CancelledByRefresh)
            )
            .feedback
            .is_some()
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::LoginPending);
    assert!(!state.request_in_flight());

    let emitted = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let mut emitted_state = CommercialAuthorizationUiState::default();
    let emitted_start = emitted_state.begin_login(epoch()).expect("another login starts");
    let emitted_control = emitted_state
        .begin_login_control(epoch())
        .expect("control starts beside login");
    emitted_state.apply_emit(emitted.clone());
    assert_eq!(
        emitted_state
            .finish_login_start(
                emitted_start,
                Some(epoch_generation(2)),
                Ok(CommercialLoginStartOutcome::Complete {
                    authorization: emitted.clone(),
                }),
            )
            .feedback,
        None
    );
    assert_eq!(emitted_state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(emitted_state.view(), Some(&emitted));
    assert!(!emitted_state.login_control_in_flight());
    assert_eq!(
        emitted_state
            .finish_login_refresh(
                emitted_control,
                Some(epoch_generation(2)),
                Ok(CommercialLoginRefreshOutcome::Current {
                    authorization: view(
                        CommercialSessionView::SignedOut,
                        CommercialAccessView::LocalOnly,
                        CommercialTierView::None,
                        false,
                        None,
                        CommercialPrimaryAction::SignIn,
                    ),
                }),
            )
            .feedback,
        None
    );
    assert_eq!(emitted_state.view(), Some(&emitted));
}

#[test]
fn commercial_authorization_refresh_cancelled_waits_for_current_projection_without_warning() {
    let initial = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        CommercialTierView::None,
        false,
        None,
        CommercialPrimaryAction::SignIn,
    );
    let authoritative = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::SignIn,
    );
    let mut state = CommercialAuthorizationUiState::default();
    state.apply_emit(initial.clone());
    let start = state.begin_login(epoch()).expect("login starts");
    let refresh = state
        .begin_login_control(epoch())
        .expect("refresh control starts beside login");

    assert_eq!(
        state
            .finish_login_refresh(
                refresh,
                Some(epoch()),
                Ok(CommercialLoginRefreshOutcome::Cancelled {
                    authorization: authoritative.clone(),
                }),
            )
            .feedback,
        None
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(state.view(), Some(&authoritative));
    assert_eq!(
        state
            .finish_login_start(
                start,
                Some(epoch()),
                Ok(CommercialLoginStartOutcome::CancelledByRefresh)
            )
            .feedback,
        None
    );
    assert_eq!(state.view(), Some(&authoritative));

    let emitted = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 2, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let mut stale_cancelled_state = CommercialAuthorizationUiState::default();
    stale_cancelled_state.apply_emit(initial);
    let stale_start = stale_cancelled_state.begin_login(epoch()).expect("login starts");
    let stale_refresh = stale_cancelled_state
        .begin_login_control(epoch())
        .expect("refresh control starts");
    stale_cancelled_state.apply_emit(emitted.clone());

    assert_eq!(
        stale_cancelled_state
            .finish_login_refresh(
                stale_refresh,
                Some(epoch_generation(2)),
                Ok(CommercialLoginRefreshOutcome::Cancelled {
                    authorization: authoritative,
                }),
            )
            .feedback,
        None
    );
    assert_eq!(stale_cancelled_state.view(), Some(&emitted));
    assert_eq!(stale_cancelled_state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(
        stale_cancelled_state
            .finish_login_start(
                stale_start,
                Some(epoch_generation(2)),
                Ok(CommercialLoginStartOutcome::CancelledByRefresh),
            )
            .feedback,
        None
    );
    assert_eq!(stale_cancelled_state.view(), Some(&emitted));
}

#[test]
fn commercial_authorization_refresh_current_keeps_real_start_failure_visible() {
    let current = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        CommercialTierView::None,
        false,
        None,
        CommercialPrimaryAction::SignIn,
    );
    let mut state = CommercialAuthorizationUiState::default();
    state.apply_emit(current.clone());
    let start = state.begin_login(epoch()).expect("login starts");
    let refresh = state.begin_login_control(epoch()).expect("refresh control starts");

    assert_eq!(
        state
            .finish_login_refresh(
                refresh,
                Some(epoch()),
                Ok(CommercialLoginRefreshOutcome::Current {
                    authorization: current.clone(),
                }),
            )
            .feedback,
        None
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::LoginPending);
    assert_eq!(
        state
            .finish_login_start(start, Some(epoch()), Err(CommercialLoginFailureKind::Failed))
            .feedback,
        Some("settings-commercial-login-failed")
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);

    let emitted = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let mut stale_refresh_state = CommercialAuthorizationUiState::default();
    stale_refresh_state.apply_emit(current.clone());
    let stale_start = stale_refresh_state.begin_login(epoch()).expect("login starts");
    let stale_refresh = stale_refresh_state
        .begin_login_control(epoch())
        .expect("refresh control starts");
    stale_refresh_state.apply_emit(emitted.clone());

    assert_eq!(
        stale_refresh_state
            .finish_login_refresh(
                stale_refresh,
                Some(epoch_generation(2)),
                Ok(CommercialLoginRefreshOutcome::Current {
                    authorization: current.clone(),
                }),
            )
            .feedback,
        None
    );
    assert_eq!(stale_refresh_state.view(), Some(&emitted));
    assert_eq!(
        stale_refresh_state.phase(),
        CommercialAuthorizationUiPhase::LoginPending
    );
    assert_eq!(
        stale_refresh_state
            .finish_login_start(
                stale_start,
                Some(epoch_generation(2)),
                Err(CommercialLoginFailureKind::Failed),
            )
            .feedback,
        None
    );
    assert_eq!(stale_refresh_state.view(), Some(&emitted));
    assert_eq!(stale_refresh_state.phase(), CommercialAuthorizationUiPhase::Stable);

    let mut stale_refresh_error_state = CommercialAuthorizationUiState::default();
    stale_refresh_error_state.apply_emit(current);
    let _start = stale_refresh_error_state.begin_login(epoch()).expect("login starts");
    let stale_refresh_error = stale_refresh_error_state
        .begin_login_control(epoch())
        .expect("refresh control starts");
    stale_refresh_error_state.apply_emit(emitted.clone());
    assert_eq!(
        stale_refresh_error_state
            .finish_login_refresh(stale_refresh_error, Some(epoch_generation(2)), Err(()))
            .feedback,
        None
    );
    assert_eq!(stale_refresh_error_state.view(), Some(&emitted));
    assert_eq!(
        stale_refresh_error_state.phase(),
        CommercialAuthorizationUiPhase::LoginPending
    );
}

#[test]
fn commercial_authorization_cancelled_by_refresh_is_silent_and_does_not_overwrite_refresh() {
    let authoritative = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::Active,
        CommercialTierView::Trial,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 3 }),
        CommercialPrimaryAction::SignIn,
    );
    let mut state = CommercialAuthorizationUiState::default();
    let start = state.begin_login(epoch()).expect("login starts");
    let refresh = state.begin_login_control(epoch()).expect("refresh starts");
    assert_eq!(
        state
            .finish_login_refresh(
                refresh,
                Some(epoch()),
                Ok(CommercialLoginRefreshOutcome::Cancelled {
                    authorization: authoritative.clone(),
                }),
            )
            .feedback,
        None
    );

    assert_eq!(
        state
            .finish_login_start(
                start,
                Some(epoch()),
                Ok(CommercialLoginStartOutcome::CancelledByRefresh)
            )
            .feedback,
        None
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert_eq!(state.view(), Some(&authoritative));
}

#[test]
fn commercial_authorization_reopen_keeps_pending_and_failure_remains_cancelable() {
    let mut state = CommercialAuthorizationUiState::default();
    let start = state.begin_login(epoch()).expect("login starts");
    let reopen = state.begin_login_control(epoch()).expect("reopen starts");
    assert_eq!(state.finish_login_reopen(reopen, Some(epoch()), Ok(())).feedback, None);
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::LoginPending);

    let failed_reopen = state.begin_login_control(epoch()).expect("another reopen can start");
    assert_eq!(
        state
            .finish_login_reopen(failed_reopen, Some(epoch()), Err(()))
            .feedback,
        Some("settings-commercial-login-reopen-failed")
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::LoginPending);
    let late_reopen = state
        .begin_login_control(epoch())
        .expect("refresh remains available after reopen failure");
    assert_eq!(
        state
            .finish_login_start(start, Some(epoch()), Err(CommercialLoginFailureKind::Failed))
            .feedback,
        Some("settings-commercial-login-failed")
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
    assert!(!state.login_control_in_flight());
    assert_eq!(
        state.finish_login_reopen(late_reopen, Some(epoch()), Err(())).feedback,
        None
    );
    assert_eq!(
        state.phase(),
        CommercialAuthorizationUiPhase::Stable,
        "a late reopen completion must not restore pending after start finished"
    );
    assert!(
        state
            .begin_action(epoch(), Some(CommercialAuthorizationUiPhase::Verifying))
            .is_some(),
        "a terminal start must immediately reopen the stable mutation gate"
    );

    let emitted = view(
        CommercialSessionView::SignedIn,
        CommercialAccessView::Active,
        CommercialTierView::Founder,
        true,
        Some(CommercialDeviceQuotaView { active: 1, limit: 10 }),
        CommercialPrimaryAction::OpenAccountCenter,
    );
    let mut stale_reopen_error_state = CommercialAuthorizationUiState::default();
    let _start = stale_reopen_error_state.begin_login(epoch()).expect("login starts");
    let stale_reopen_error = stale_reopen_error_state
        .begin_login_control(epoch())
        .expect("reopen starts");
    stale_reopen_error_state.apply_emit(emitted.clone());
    assert_eq!(
        stale_reopen_error_state
            .finish_login_reopen(stale_reopen_error, Some(epoch_generation(2)), Err(()))
            .feedback,
        None
    );
    assert_eq!(stale_reopen_error_state.view(), Some(&emitted));
    assert_eq!(
        stale_reopen_error_state.phase(),
        CommercialAuthorizationUiPhase::LoginPending
    );
}

#[test]
fn commercial_authorization_cached_reload_restores_only_pending_not_terminal() {
    let projection = view(
        CommercialSessionView::SignedOut,
        CommercialAccessView::LocalOnly,
        CommercialTierView::None,
        false,
        None,
        CommercialPrimaryAction::SignIn,
    );
    let mut state = CommercialAuthorizationUiState::default();
    let pending = state.begin_reload(epoch()).expect("cached reload starts");
    assert_eq!(
        state.finish_cached_reload(
            pending,
            Some(epoch()),
            Ok((projection.clone(), CommercialCurrentLoginState::Pending)),
        ),
        CommercialAuthorizationCompletionDisposition::Applied
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::LoginPending);

    let idle = state.begin_reload(epoch()).expect("next cached reload starts");
    assert_eq!(
        state.finish_cached_reload(idle, Some(epoch()), Ok((projection, CommercialCurrentLoginState::Idle)),),
        CommercialAuthorizationCompletionDisposition::Applied
    );
    assert_eq!(state.phase(), CommercialAuthorizationUiPhase::Stable);
}

#[test]
fn commercial_authorization_login_control_lane_blocks_other_mutations_and_duplicate_controls() {
    let mut state = CommercialAuthorizationUiState::default();
    let start = state.begin_login(epoch()).expect("login starts");
    let control = state
        .begin_login_control(epoch())
        .expect("one control may overlap login");

    assert!(state.request_in_flight());
    assert!(state.login_control_in_flight());
    assert!(
        state.begin_login_control(epoch()).is_none(),
        "duplicate control is blocked"
    );
    assert!(
        state
            .begin_action(epoch(), Some(CommercialAuthorizationUiPhase::Verifying))
            .is_none(),
        "other mutations are blocked"
    );
    assert!(state.begin_reload(epoch()).is_none(), "authority refresh is blocked");

    assert_eq!(state.finish_login_reopen(control, Some(epoch()), Ok(())).feedback, None);
    assert!(
        state.request_in_flight(),
        "control completion does not consume start token"
    );
    assert_eq!(
        state
            .finish_login_start(start, Some(epoch()), Err(CommercialLoginFailureKind::Expired))
            .feedback,
        Some("settings-commercial-login-expired")
    );
}
