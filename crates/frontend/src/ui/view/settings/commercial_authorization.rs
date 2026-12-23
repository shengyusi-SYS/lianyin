use bevy::{
    ecs::{relationship::RelatedSpawner, spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui_widgets::observe,
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::commercial_authorization::{
    CommercialAccessView, CommercialAuthorizationMutationOutcome, CommercialAuthorizationView,
    CommercialBrowserLoginIntent, CommercialCurrentLoginState, CommercialLoginRefreshOutcome,
    CommercialLoginStartOutcome, CommercialPageKind, CommercialPrimaryAction, CommercialSessionView,
    CommercialTierView,
};
use lianyin_share::structs::invoke::{InvokeSenderTrait, OpenCommercialPageInvoke, StartCommercialLoginInvoke};
use tracing::warn;
use ui_widget::design_system as ds;
use ui_widget::{TapActivate, ThemeBackgroundColor, ThemeTextColor, Tooltip, tokens};

use super::{SettingsTab, SettingsTabContent};
use crate::{
    i18n::I18n,
    plugin::{
        AsyncTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    ui::{
        ui_event::{CommercialAuthorizationChanged, WarningEvent},
        view::settings::OpenSettingsCategory,
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CommercialAuthorizationUiPhase {
    Stable,
    Verifying,
    LoginPending,
    ExternalPending(CommercialPageKind),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CommercialQuotaPresentation {
    LoginRequired,
    Unchecked,
    NotSubscribed,
    Verifying,
    Known { active: u8, limit: u8 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CommercialUiAction {
    SignIn,
    SignOut,
    StartTrial,
    EnableCurrentDevice,
    OpenPage(CommercialPageKind),
    Refresh,
    Reopen(CommercialPageKind),
    RefreshBrowserLogin,
    ReopenBrowserLogin,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CommercialAuthorizationPresentation {
    pub title_key: &'static str,
    pub badge_key: &'static str,
    pub summary_key: &'static str,
    pub account_key: &'static str,
    pub tier_key: &'static str,
    pub activation_key: &'static str,
    pub quota: CommercialQuotaPresentation,
    pub trial_days_remaining: Option<u64>,
    pub primary_action: Option<CommercialUiAction>,
    pub secondary_action: Option<CommercialUiAction>,
    pub show_refresh: bool,
    pub show_sign_out: bool,
    pub show_manage_quota: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum CommercialAuthorizationLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CommercialAuthorizationCompletionDisposition {
    Ignored,
    CleanedStale,
    Applied,
}

impl CommercialAuthorizationCompletionDisposition {
    fn should_render(self) -> bool {
        self != Self::Ignored
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CommercialAuthorizationCompletion {
    pub(super) disposition: CommercialAuthorizationCompletionDisposition,
    pub(super) feedback: Option<&'static str>,
}

impl CommercialAuthorizationCompletion {
    const fn new(disposition: CommercialAuthorizationCompletionDisposition, feedback: Option<&'static str>) -> Self {
        Self { disposition, feedback }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CommercialAuthorizationRequestToken {
    pub(super) epoch: CommercialAuthorizationUiEpoch,
    pub(super) request_id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CommercialAuthorizationControlToken {
    epoch: CommercialAuthorizationUiEpoch,
    request_id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CommercialLoginFailureKind {
    Failed,
    Expired,
}

#[derive(Resource, Clone, Debug, Default)]
pub(super) struct CommercialAuthorizationUiState {
    view: Option<CommercialAuthorizationView>,
    phase: Option<CommercialAuthorizationUiPhase>,
    load_state: CommercialAuthorizationLoadState,
    request_in_flight: Option<u64>,
    next_request_id: u64,
    login_control_in_flight: Option<u64>,
    next_login_control_id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommercialAuthorizationSurface {
    Settings,
    Onboarding,
}

pub(super) fn commercial_authorization_footer_note_keys(
    view: &CommercialAuthorizationView,
    surface: CommercialAuthorizationSurface,
) -> Vec<&'static str> {
    let mut keys = Vec::with_capacity(2);
    if view.online_required_for_account_actions {
        keys.push("settings-commercial-online-note");
    }
    if surface == CommercialAuthorizationSurface::Settings && view.should_show_account_switch_reminder() {
        keys.push("settings-commercial-account-switch-reminder");
    }
    keys
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CommercialAuthorizationUiEpoch {
    pub(crate) owner: Entity,
    pub(crate) generation: u64,
    pub(crate) surface: CommercialAuthorizationSurface,
}

#[derive(Resource, Debug, Default)]
pub(super) struct ActiveCommercialAuthorizationTarget {
    owner: Option<Entity>,
    surface: Option<CommercialAuthorizationSurface>,
    generation: u64,
}

impl ActiveCommercialAuthorizationTarget {
    fn advance(&mut self) {
        self.generation = self.generation.checked_add(1).unwrap_or(1);
    }

    pub(super) fn activate(
        &mut self,
        owner: Entity,
        surface: CommercialAuthorizationSurface,
    ) -> CommercialAuthorizationUiEpoch {
        self.advance();
        self.owner = Some(owner);
        self.surface = Some(surface);
        CommercialAuthorizationUiEpoch {
            owner,
            generation: self.generation,
            surface,
        }
    }

    pub(super) fn deactivate(&mut self, owner: Entity) -> bool {
        if self.owner != Some(owner) {
            return false;
        }
        self.advance();
        self.owner = None;
        self.surface = None;
        true
    }

    pub(super) fn active(&self) -> Option<CommercialAuthorizationUiEpoch> {
        self.owner.map(|owner| CommercialAuthorizationUiEpoch {
            owner,
            generation: self.generation,
            surface: self.surface.expect("an active owner always has a surface"),
        })
    }

    pub(super) fn advance_for_emit(&mut self) -> Option<CommercialAuthorizationUiEpoch> {
        self.owner?;
        self.advance();
        self.active()
    }

    #[cfg(test)]
    pub(super) fn matches(&self, epoch: CommercialAuthorizationUiEpoch) -> bool {
        self.active() == Some(epoch)
    }
}

impl CommercialAuthorizationUiState {
    pub(super) fn phase(&self) -> CommercialAuthorizationUiPhase {
        self.phase.unwrap_or(CommercialAuthorizationUiPhase::Stable)
    }

    pub(super) fn access(&self) -> Option<CommercialAccessView> {
        self.view.as_ref().map(|view| view.access)
    }

    pub(super) fn view(&self) -> Option<&CommercialAuthorizationView> {
        self.view.as_ref()
    }

    #[cfg(test)]
    pub(super) fn request_in_flight(&self) -> bool {
        self.request_in_flight.is_some()
    }

    #[cfg(test)]
    pub(super) fn login_control_in_flight(&self) -> bool {
        self.login_control_in_flight.is_some()
    }

    fn reserve_request(&mut self, epoch: CommercialAuthorizationUiEpoch) -> CommercialAuthorizationRequestToken {
        self.next_request_id = self.next_request_id.checked_add(1).unwrap_or(1);
        self.request_in_flight = Some(self.next_request_id);
        CommercialAuthorizationRequestToken {
            epoch,
            request_id: self.next_request_id,
        }
    }

    pub(super) fn reset_transient(&mut self, clear_view: bool) {
        self.request_in_flight = None;
        self.login_control_in_flight = None;
        self.phase = None;
        self.load_state = CommercialAuthorizationLoadState::Idle;
        if clear_view {
            self.view = None;
        }
    }

    pub(super) fn begin_action(
        &mut self,
        epoch: CommercialAuthorizationUiEpoch,
        phase: Option<CommercialAuthorizationUiPhase>,
    ) -> Option<CommercialAuthorizationRequestToken> {
        if self.request_in_flight.is_some()
            || self.login_control_in_flight.is_some()
            || self.phase() == CommercialAuthorizationUiPhase::LoginPending
        {
            return None;
        }
        let token = self.reserve_request(epoch);
        if let Some(phase) = phase {
            self.phase = Some(phase);
        }
        self.load_state = CommercialAuthorizationLoadState::Ready;
        Some(token)
    }

    pub(super) fn begin_reload(
        &mut self,
        epoch: CommercialAuthorizationUiEpoch,
    ) -> Option<CommercialAuthorizationRequestToken> {
        if self.request_in_flight.is_some() || self.login_control_in_flight.is_some() {
            return None;
        }
        let token = self.reserve_request(epoch);
        self.phase = Some(if self.view.is_some() {
            CommercialAuthorizationUiPhase::Verifying
        } else {
            CommercialAuthorizationUiPhase::Stable
        });
        self.load_state = CommercialAuthorizationLoadState::Loading;
        Some(token)
    }

    pub(super) fn complete_action(
        &mut self,
        token: CommercialAuthorizationRequestToken,
        active_epoch: Option<CommercialAuthorizationUiEpoch>,
    ) -> CommercialAuthorizationCompletionDisposition {
        if self.request_in_flight != Some(token.request_id) {
            return CommercialAuthorizationCompletionDisposition::Ignored;
        }
        self.request_in_flight = None;
        if active_epoch != Some(token.epoch) {
            self.phase = Some(CommercialAuthorizationUiPhase::Stable);
            self.load_state = CommercialAuthorizationLoadState::Ready;
            return CommercialAuthorizationCompletionDisposition::CleanedStale;
        }
        CommercialAuthorizationCompletionDisposition::Applied
    }

    pub(super) fn finish_mutation_outcome(
        &mut self,
        token: CommercialAuthorizationRequestToken,
        active_epoch: Option<CommercialAuthorizationUiEpoch>,
        outcome: CommercialAuthorizationMutationOutcome,
    ) -> CommercialAuthorizationCompletion {
        let matches_paired_conflict_emit =
            self.mutation_outcome_is_relevant(token, active_epoch, &outcome) && active_epoch != Some(token.epoch);
        if matches_paired_conflict_emit {
            self.request_in_flight = None;
            self.phase = Some(CommercialAuthorizationUiPhase::Stable);
            self.load_state = CommercialAuthorizationLoadState::Ready;
            return CommercialAuthorizationCompletion::new(
                CommercialAuthorizationCompletionDisposition::Applied,
                Some("settings-commercial-state-refreshed-retry"),
            );
        }
        let disposition = self.complete_action(token, active_epoch);
        if disposition != CommercialAuthorizationCompletionDisposition::Applied {
            return CommercialAuthorizationCompletion::new(disposition, None);
        }
        self.phase = Some(CommercialAuthorizationUiPhase::Stable);
        self.load_state = CommercialAuthorizationLoadState::Ready;
        match outcome {
            CommercialAuthorizationMutationOutcome::Complete { authorization } => {
                self.view = Some(authorization);
                CommercialAuthorizationCompletion::new(disposition, None)
            }
            CommercialAuthorizationMutationOutcome::ConflictRefreshed { authorization } => {
                self.view = Some(authorization);
                CommercialAuthorizationCompletion::new(disposition, Some("settings-commercial-state-refreshed-retry"))
            }
        }
    }

    fn mutation_outcome_is_relevant(
        &self,
        token: CommercialAuthorizationRequestToken,
        active_epoch: Option<CommercialAuthorizationUiEpoch>,
        outcome: &CommercialAuthorizationMutationOutcome,
    ) -> bool {
        self.request_in_flight == Some(token.request_id)
            && (active_epoch == Some(token.epoch)
                || matches!(
                    outcome,
                    CommercialAuthorizationMutationOutcome::ConflictRefreshed { authorization }
                        if self.matches_authorization_emit(token, active_epoch, authorization)
                ))
    }

    fn matches_authorization_emit(
        &self,
        token: CommercialAuthorizationRequestToken,
        active_epoch: Option<CommercialAuthorizationUiEpoch>,
        authorization: &CommercialAuthorizationView,
    ) -> bool {
        self.view.as_ref() == Some(authorization)
            && active_epoch.is_some_and(|epoch| {
                epoch.owner == token.epoch.owner
                    && epoch.surface == token.epoch.surface
                    && epoch.generation != token.epoch.generation
            })
    }

    pub(super) fn finish_reload(
        &mut self,
        token: CommercialAuthorizationRequestToken,
        active_epoch: Option<CommercialAuthorizationUiEpoch>,
        result: Result<CommercialAuthorizationView, ()>,
    ) -> CommercialAuthorizationCompletionDisposition {
        let disposition = self.complete_action(token, active_epoch);
        if disposition != CommercialAuthorizationCompletionDisposition::Applied {
            return disposition;
        }
        self.phase = Some(CommercialAuthorizationUiPhase::Stable);
        match result {
            Ok(view) => {
                self.view = Some(view);
                self.load_state = CommercialAuthorizationLoadState::Ready;
            }
            Err(()) => {
                self.load_state = CommercialAuthorizationLoadState::Failed;
            }
        }
        disposition
    }

    pub(super) fn finish_cached_reload(
        &mut self,
        token: CommercialAuthorizationRequestToken,
        active_epoch: Option<CommercialAuthorizationUiEpoch>,
        result: Result<(CommercialAuthorizationView, CommercialCurrentLoginState), ()>,
    ) -> CommercialAuthorizationCompletionDisposition {
        let disposition = self.complete_action(token, active_epoch);
        if disposition != CommercialAuthorizationCompletionDisposition::Applied {
            return disposition;
        }
        match result {
            Ok((view, current_login)) => {
                self.view = Some(view);
                self.phase = Some(match current_login {
                    CommercialCurrentLoginState::Idle => CommercialAuthorizationUiPhase::Stable,
                    CommercialCurrentLoginState::Pending => CommercialAuthorizationUiPhase::LoginPending,
                });
                self.load_state = CommercialAuthorizationLoadState::Ready;
            }
            Err(()) => {
                self.phase = Some(CommercialAuthorizationUiPhase::Stable);
                self.load_state = CommercialAuthorizationLoadState::Failed;
            }
        }
        disposition
    }

    pub(super) fn begin_login(
        &mut self,
        epoch: CommercialAuthorizationUiEpoch,
    ) -> Option<CommercialAuthorizationRequestToken> {
        if self.request_in_flight.is_some()
            || self.login_control_in_flight.is_some()
            || self.phase() == CommercialAuthorizationUiPhase::LoginPending
        {
            return None;
        }
        let token = self.reserve_request(epoch);
        self.phase = Some(CommercialAuthorizationUiPhase::LoginPending);
        self.load_state = CommercialAuthorizationLoadState::Ready;
        Some(token)
    }

    pub(super) fn begin_login_control(
        &mut self,
        epoch: CommercialAuthorizationUiEpoch,
    ) -> Option<CommercialAuthorizationControlToken> {
        if self.phase() != CommercialAuthorizationUiPhase::LoginPending || self.login_control_in_flight.is_some() {
            return None;
        }
        self.next_login_control_id = self.next_login_control_id.checked_add(1).unwrap_or(1);
        self.login_control_in_flight = Some(self.next_login_control_id);
        Some(CommercialAuthorizationControlToken {
            epoch,
            request_id: self.next_login_control_id,
        })
    }

    fn complete_login_control(
        &mut self,
        token: CommercialAuthorizationControlToken,
        active_epoch: Option<CommercialAuthorizationUiEpoch>,
    ) -> CommercialAuthorizationCompletionDisposition {
        if self.login_control_in_flight != Some(token.request_id) {
            return CommercialAuthorizationCompletionDisposition::Ignored;
        }
        self.login_control_in_flight = None;
        if active_epoch == Some(token.epoch) {
            CommercialAuthorizationCompletionDisposition::Applied
        } else {
            CommercialAuthorizationCompletionDisposition::CleanedStale
        }
    }

    pub(super) fn finish_login_start(
        &mut self,
        token: CommercialAuthorizationRequestToken,
        active_epoch: Option<CommercialAuthorizationUiEpoch>,
        result: Result<CommercialLoginStartOutcome, CommercialLoginFailureKind>,
    ) -> CommercialAuthorizationCompletion {
        if self.request_in_flight != Some(token.request_id) {
            return CommercialAuthorizationCompletion::new(CommercialAuthorizationCompletionDisposition::Ignored, None);
        }
        self.request_in_flight = None;
        let result_is_current = active_epoch == Some(token.epoch)
            || matches!(&result, Ok(CommercialLoginStartOutcome::ActivationFailed { authorization })
                if self.matches_authorization_emit(token, active_epoch, authorization));
        if !matches!(&result, Ok(CommercialLoginStartOutcome::CancelledByRefresh)) {
            self.login_control_in_flight = None;
        }
        if !result_is_current {
            if !matches!(&result, Ok(CommercialLoginStartOutcome::CancelledByRefresh)) {
                self.phase = Some(CommercialAuthorizationUiPhase::Stable);
                self.load_state = CommercialAuthorizationLoadState::Ready;
            }
            return CommercialAuthorizationCompletion::new(
                CommercialAuthorizationCompletionDisposition::CleanedStale,
                None,
            );
        }
        match result {
            Ok(CommercialLoginStartOutcome::Complete { authorization }) => {
                self.view = Some(authorization);
                self.phase = Some(CommercialAuthorizationUiPhase::Stable);
                self.load_state = CommercialAuthorizationLoadState::Ready;
                CommercialAuthorizationCompletion::new(CommercialAuthorizationCompletionDisposition::Applied, None)
            }
            Ok(CommercialLoginStartOutcome::CancelledByRefresh) => {
                CommercialAuthorizationCompletion::new(CommercialAuthorizationCompletionDisposition::Applied, None)
            }
            Ok(CommercialLoginStartOutcome::ActivationFailed { authorization }) => {
                let quota_full = commercial_device_quota_full(&authorization);
                self.view = Some(authorization);
                self.phase = Some(CommercialAuthorizationUiPhase::Stable);
                self.load_state = CommercialAuthorizationLoadState::Ready;
                CommercialAuthorizationCompletion::new(
                    CommercialAuthorizationCompletionDisposition::Applied,
                    (!quota_full).then_some("settings-commercial-login-activation-failed"),
                )
            }
            Err(failure) => {
                self.phase = Some(CommercialAuthorizationUiPhase::Stable);
                self.load_state = CommercialAuthorizationLoadState::Ready;
                CommercialAuthorizationCompletion::new(
                    CommercialAuthorizationCompletionDisposition::Applied,
                    Some(match failure {
                        CommercialLoginFailureKind::Failed => "settings-commercial-login-failed",
                        CommercialLoginFailureKind::Expired => "settings-commercial-login-expired",
                    }),
                )
            }
        }
    }

    pub(super) fn finish_login_refresh(
        &mut self,
        token: CommercialAuthorizationControlToken,
        active_epoch: Option<CommercialAuthorizationUiEpoch>,
        result: Result<CommercialLoginRefreshOutcome, ()>,
    ) -> CommercialAuthorizationCompletion {
        let disposition = self.complete_login_control(token, active_epoch);
        if disposition == CommercialAuthorizationCompletionDisposition::Ignored {
            return CommercialAuthorizationCompletion::new(disposition, None);
        }
        if disposition == CommercialAuthorizationCompletionDisposition::CleanedStale {
            if matches!(&result, Ok(CommercialLoginRefreshOutcome::Cancelled { .. })) {
                self.phase = Some(CommercialAuthorizationUiPhase::Stable);
                self.load_state = CommercialAuthorizationLoadState::Ready;
            }
            return CommercialAuthorizationCompletion::new(disposition, None);
        }
        match result {
            Ok(CommercialLoginRefreshOutcome::Cancelled { authorization }) => {
                self.view = Some(authorization);
                self.phase = Some(CommercialAuthorizationUiPhase::Stable);
                self.load_state = CommercialAuthorizationLoadState::Ready;
                CommercialAuthorizationCompletion::new(disposition, None)
            }
            Ok(CommercialLoginRefreshOutcome::Current { authorization }) => {
                self.view = Some(authorization);
                self.phase = Some(if self.request_in_flight.is_some() {
                    CommercialAuthorizationUiPhase::LoginPending
                } else {
                    CommercialAuthorizationUiPhase::Stable
                });
                self.load_state = CommercialAuthorizationLoadState::Ready;
                CommercialAuthorizationCompletion::new(disposition, None)
            }
            Err(()) => CommercialAuthorizationCompletion::new(disposition, Some("settings-commercial-login-failed")),
        }
    }

    pub(super) fn finish_login_reopen(
        &mut self,
        token: CommercialAuthorizationControlToken,
        active_epoch: Option<CommercialAuthorizationUiEpoch>,
        result: Result<(), ()>,
    ) -> CommercialAuthorizationCompletion {
        let disposition = self.complete_login_control(token, active_epoch);
        let feedback = (disposition == CommercialAuthorizationCompletionDisposition::Applied)
            .then(|| result.err().map(|()| "settings-commercial-login-reopen-failed"))
            .flatten();
        CommercialAuthorizationCompletion::new(disposition, feedback)
    }

    pub(super) fn apply_emit(&mut self, view: CommercialAuthorizationView) {
        self.view = Some(view);
        if self.request_in_flight.is_none() {
            self.phase = Some(CommercialAuthorizationUiPhase::Stable);
        }
        self.load_state = CommercialAuthorizationLoadState::Ready;
    }

    pub(super) fn seed_from_startup(&mut self, view: CommercialAuthorizationView) {
        if self.view.is_none() && self.request_in_flight.is_none() {
            self.apply_emit(view);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CommercialAuthorizationReloadMode {
    CachedProjection,
    AuthorityRefresh,
}

#[derive(Event)]
pub(super) struct ReloadCommercialAuthorization {
    pub(super) mode: CommercialAuthorizationReloadMode,
}

impl ReloadCommercialAuthorization {
    pub(super) const fn cached() -> Self {
        Self {
            mode: CommercialAuthorizationReloadMode::CachedProjection,
        }
    }
}

#[derive(Event)]
pub(super) struct CommercialActionRequested(CommercialUiAction);

pub(super) fn commercial_authorization_reload_mode(
    action: CommercialUiAction,
) -> Option<CommercialAuthorizationReloadMode> {
    match action {
        CommercialUiAction::Refresh => Some(CommercialAuthorizationReloadMode::AuthorityRefresh),
        _ => None,
    }
}

fn stable_primary_action(view: &CommercialAuthorizationView) -> Option<CommercialUiAction> {
    match view.primary_action {
        CommercialPrimaryAction::SignIn => Some(CommercialUiAction::SignIn),
        CommercialPrimaryAction::StartTrial => Some(CommercialUiAction::StartTrial),
        CommercialPrimaryAction::OpenEntitlements => {
            Some(CommercialUiAction::OpenPage(CommercialPageKind::Entitlements))
        }
        CommercialPrimaryAction::OpenAccountCenter => {
            Some(CommercialUiAction::OpenPage(CommercialPageKind::AccountCenter))
        }
        CommercialPrimaryAction::EnableCurrent => Some(CommercialUiAction::EnableCurrentDevice),
        CommercialPrimaryAction::None => None,
    }
}

fn commercial_device_quota_full(view: &CommercialAuthorizationView) -> bool {
    view.device_quota.is_some_and(|quota| quota.active >= quota.limit) && !view.current_device_enabled
}

fn stable_secondary_action(
    view: &CommercialAuthorizationView,
    primary_action: Option<CommercialUiAction>,
) -> Option<CommercialUiAction> {
    if commercial_device_quota_full(view) {
        return None;
    }
    let entitlements = CommercialUiAction::OpenPage(CommercialPageKind::Entitlements);
    if primary_action == Some(entitlements) {
        return None;
    }
    if view.session == CommercialSessionView::SignedOut
        || view.tier == CommercialTierView::None
        || view.tier == CommercialTierView::Trial
    {
        return Some(entitlements);
    }
    None
}

pub(super) fn commercial_authorization_presentation(
    view: &CommercialAuthorizationView,
    phase: CommercialAuthorizationUiPhase,
    now: u64,
) -> CommercialAuthorizationPresentation {
    if let CommercialAuthorizationUiPhase::ExternalPending(page) = phase {
        return CommercialAuthorizationPresentation {
            title_key: "settings-commercial-title-platform-pending",
            badge_key: "settings-commercial-badge-awaiting-return",
            summary_key: "settings-commercial-summary-platform-pending",
            account_key: "settings-commercial-value-verifying",
            tier_key: "settings-commercial-value-verifying",
            activation_key: "settings-commercial-value-verifying",
            quota: CommercialQuotaPresentation::Verifying,
            trial_days_remaining: None,
            primary_action: Some(CommercialUiAction::Refresh),
            secondary_action: Some(CommercialUiAction::Reopen(page)),
            show_refresh: false,
            show_sign_out: false,
            show_manage_quota: false,
        };
    }
    if phase == CommercialAuthorizationUiPhase::Verifying {
        return CommercialAuthorizationPresentation {
            title_key: "settings-commercial-title-verifying",
            badge_key: "settings-commercial-badge-verifying",
            summary_key: "settings-commercial-summary-verifying",
            account_key: "settings-commercial-value-verifying",
            tier_key: "settings-commercial-value-verifying",
            activation_key: "settings-commercial-value-verifying",
            quota: CommercialQuotaPresentation::Verifying,
            trial_days_remaining: None,
            primary_action: None,
            secondary_action: None,
            show_refresh: false,
            show_sign_out: false,
            show_manage_quota: false,
        };
    }
    if phase == CommercialAuthorizationUiPhase::LoginPending {
        return CommercialAuthorizationPresentation {
            title_key: "settings-commercial-title-login-pending",
            badge_key: "settings-commercial-badge-login-pending",
            summary_key: "settings-commercial-summary-login-pending",
            account_key: "settings-commercial-value-verifying",
            tier_key: "settings-commercial-value-verifying",
            activation_key: "settings-commercial-value-verifying",
            quota: CommercialQuotaPresentation::Verifying,
            trial_days_remaining: None,
            primary_action: Some(CommercialUiAction::RefreshBrowserLogin),
            secondary_action: Some(CommercialUiAction::ReopenBrowserLogin),
            show_refresh: false,
            show_sign_out: false,
            show_manage_quota: false,
        };
    }

    let signed_out = view.session == CommercialSessionView::SignedOut;
    let quota_full = commercial_device_quota_full(view);
    let active = view.access == CommercialAccessView::Active && view.current_device_enabled;
    let trial_days_remaining = (!signed_out && view.tier == CommercialTierView::Trial)
        .then_some(view.trial_expires_at)
        .flatten()
        .filter(|expires_at| *expires_at > now)
        .map(|expires_at| (expires_at - now).div_ceil(24 * 60 * 60));
    let title_key = if signed_out {
        "settings-commercial-title-signed-out"
    } else {
        match (view.tier, active) {
            (CommercialTierView::Founder, true) => "settings-commercial-title-founder-active",
            (CommercialTierView::Founder, false) => "settings-commercial-title-founder-subscribed",
            (CommercialTierView::Trial, true) => "settings-commercial-title-trial-active",
            (CommercialTierView::Trial, false) => "settings-commercial-title-trial",
            (CommercialTierView::None, _) => "settings-commercial-title-no-subscription",
        }
    };
    let badge_key = if signed_out {
        "settings-commercial-badge-signed-out"
    } else if trial_days_remaining.is_some() {
        "settings-commercial-badge-trial-remaining"
    } else if quota_full {
        "settings-commercial-badge-quota-full"
    } else if active {
        "settings-commercial-badge-subscription-valid"
    } else if view.access == CommercialAccessView::AvailableToEnable {
        "settings-commercial-badge-activation-available"
    } else {
        "settings-commercial-badge-not-subscribed"
    };
    let summary_key = if signed_out {
        "settings-commercial-summary-signed-out"
    } else if quota_full {
        "settings-commercial-summary-quota-full"
    } else if active {
        "settings-commercial-summary-cross-device"
    } else if view.access == CommercialAccessView::AvailableToEnable {
        "settings-commercial-summary-activate-device"
    } else {
        "settings-commercial-summary-no-subscription"
    };
    let quota = match view.device_quota {
        _ if signed_out => CommercialQuotaPresentation::LoginRequired,
        Some(quota) => CommercialQuotaPresentation::Known {
            active: quota.active,
            limit: quota.limit,
        },
        None if view.tier == CommercialTierView::None => CommercialQuotaPresentation::NotSubscribed,
        None => CommercialQuotaPresentation::Unchecked,
    };
    let primary_action = stable_primary_action(view);
    let secondary_action = stable_secondary_action(view, primary_action);

    let presentation = CommercialAuthorizationPresentation {
        title_key,
        badge_key,
        summary_key,
        account_key: if signed_out && active {
            "settings-commercial-account-signed-out-active"
        } else if signed_out {
            "settings-commercial-account-signed-out"
        } else {
            "settings-commercial-account-signed-in"
        },
        tier_key: match view.tier {
            CommercialTierView::None if signed_out => "settings-commercial-value-unchecked",
            CommercialTierView::None => "settings-commercial-tier-none",
            CommercialTierView::Trial => "settings-commercial-tier-trial",
            CommercialTierView::Founder => "settings-commercial-tier-founder",
        },
        activation_key: if view.current_device_enabled {
            "settings-commercial-activation-active"
        } else {
            "settings-commercial-activation-inactive"
        },
        quota,
        trial_days_remaining,
        primary_action,
        secondary_action,
        show_refresh: !signed_out,
        show_sign_out: !signed_out,
        show_manage_quota: !signed_out && view.tier != CommercialTierView::None && view.device_quota.is_some(),
    };
    presentation
}

fn now_unix_seconds() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

fn badge_label(presentation: &CommercialAuthorizationPresentation, i18n: &I18n) -> String {
    if presentation.badge_key == "settings-commercial-badge-trial-remaining" {
        let mut args = FluentArgs::new();
        args.set("days", presentation.trial_days_remaining.unwrap_or_default());
        return i18n.t_args(presentation.badge_key, &args);
    }
    i18n.t(presentation.badge_key)
}

fn action_label(action: CommercialUiAction, i18n: &I18n) -> String {
    let key = match action {
        CommercialUiAction::SignIn => "settings-commercial-action-sign-in",
        CommercialUiAction::SignOut => "settings-commercial-action-sign-out",
        CommercialUiAction::StartTrial => "settings-commercial-action-start-trial",
        CommercialUiAction::EnableCurrentDevice => "settings-commercial-action-activate",
        CommercialUiAction::OpenPage(CommercialPageKind::AccountCenter) => "settings-commercial-action-open-account",
        CommercialUiAction::OpenPage(CommercialPageKind::Entitlements) => {
            "settings-commercial-action-open-subscriptions"
        }
        CommercialUiAction::OpenPage(CommercialPageKind::Devices) => "settings-commercial-action-manage-quota",
        CommercialUiAction::OpenPage(CommercialPageKind::AccountDeletion) => "settings-commercial-action-open-account",
        CommercialUiAction::Refresh => "settings-commercial-action-refresh",
        CommercialUiAction::Reopen(_) => "settings-commercial-action-reopen",
        // The backend refresh contract cancels an uncommitted browser login. Keep
        // the internal action stable while exposing its actual effect to users.
        CommercialUiAction::RefreshBrowserLogin => "settings-commercial-login-action-cancel",
        CommercialUiAction::ReopenBrowserLogin => "settings-commercial-login-action-reopen",
    };
    i18n.t(key)
}

fn action_icon(action: CommercialUiAction, icons: &SvgIconsArc) -> bevy_resvg::prelude::UiSvg {
    match action {
        CommercialUiAction::SignIn => icons.user_check(),
        CommercialUiAction::SignOut => icons.unlink(),
        CommercialUiAction::StartTrial => icons.timer(),
        CommercialUiAction::EnableCurrentDevice => icons.shield_check(),
        CommercialUiAction::Refresh => icons.refresh_cw(),
        CommercialUiAction::RefreshBrowserLogin => icons.x(),
        CommercialUiAction::OpenPage(_) | CommercialUiAction::Reopen(_) | CommercialUiAction::ReopenBrowserLogin => {
            icons.link()
        }
    }
}

fn commercial_action_button(action: CommercialUiAction, primary: bool, icons: SvgIconsArc, i18n: I18n) -> impl Bundle {
    let label = if action == CommercialUiAction::SignIn {
        i18n.t("settings-commercial-action-sign-in-and-activate")
    } else {
        action_label(action, &i18n)
    };
    let kind = if primary && action != CommercialUiAction::RefreshBrowserLogin {
        ds::ButtonKind::Primary
    } else {
        ds::ButtonKind::Secondary
    };
    action_button(label, Some(action_icon(action, &icons)), action, kind)
}

fn action_button(
    label: String,
    icon: Option<bevy_resvg::prelude::UiSvg>,
    action: CommercialUiAction,
    kind: ds::ButtonKind,
) -> impl Bundle {
    (
        ds::labelled_button(label, kind, icon),
        observe(move |_: On<TapActivate>, mut commands: Commands| {
            commands.trigger(CommercialActionRequested(action));
        }),
    )
}

fn commercial_refresh_icon_button(icons: SvgIconsArc, i18n: I18n) -> impl Bundle {
    let label = action_label(CommercialUiAction::Refresh, &i18n);
    (
        ds::icon_button_root(label.clone(), ds::ButtonKind::Ghost),
        children![ds::button_icon(icons.refresh_cw())],
        Name::new("settings_commercial_authorization_refresh"),
        Tooltip::new(label),
        observe(|_: On<TapActivate>, mut commands: Commands| {
            commands.trigger(CommercialActionRequested(CommercialUiAction::Refresh));
        }),
    )
}

pub(super) fn commercial_authorization_tab_content(
    view: CommercialAuthorizationView,
    phase: CommercialAuthorizationUiPhase,
    surface: CommercialAuthorizationSurface,
    icons: SvgIconsArc,
    i18n: I18n,
) -> impl Bundle {
    let presentation = commercial_authorization_presentation(&view, phase, now_unix_seconds());
    (
        Name::new("settings_commercial_authorization"),
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            height: if surface == CommercialAuthorizationSurface::Settings {
                Val::Percent(100.0)
            } else {
                Val::Auto
            },
            row_gap: Val::Px(if surface == CommercialAuthorizationSurface::Settings {
                0.0
            } else {
                4.0
            }),
            padding: if surface == CommercialAuthorizationSurface::Settings {
                UiRect::ZERO
            } else {
                UiRect::axes(Val::Px(16.0), Val::Px(12.0))
            },
            overflow: if surface == CommercialAuthorizationSurface::Settings {
                Overflow {
                    x: OverflowAxis::Hidden,
                    y: OverflowAxis::Scroll,
                }
            } else {
                Overflow::visible()
            },
            ..default()
        },
        crate::ui::viewport::ViewportWidthLayout(|node, width, viewport| {
            if node.overflow.y == OverflowAxis::Scroll {
                let mobile = viewport < crate::ui::viewport::ViewportSize::Medium;
                super::apply_settings_detail_insets(node, width, viewport, 16.0);
                node.padding.top = Val::Px(if mobile { 8.0 } else { 12.0 });
            }
        }),
        ui_widget::EnhancedScroll,
        ScrollPosition(Vec2::ZERO),
        Children::spawn(SpawnWith(move |s: &mut RelatedSpawner<ChildOf>| {
            if surface == CommercialAuthorizationSurface::Settings {
                s.spawn(settings_account_page(view, phase, presentation, icons, i18n));
                return;
            }
            let primary = presentation.primary_action;
            let signed_out =
                phase == CommercialAuthorizationUiPhase::Stable && primary == Some(CommercialUiAction::SignIn);
            s.spawn((
                Node {
                    flex_wrap: FlexWrap::Wrap,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::SpaceBetween,
                    row_gap: Val::Px(8.0),
                    column_gap: Val::Px(12.0),
                    ..default()
                },
                Children::spawn(SpawnWith({
                    let icons = icons.clone();
                    let i18n = i18n.clone();
                    move |heading: &mut RelatedSpawner<ChildOf>| {
                        heading.spawn((
                            Text::new(i18n.t("post-guide-local-activation")),
                            ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                            ThemeTextColor(tokens::TEXT_PRIMARY),
                        ));
                        if signed_out {
                            heading.spawn(commercial_action_button(CommercialUiAction::SignIn, true, icons, i18n));
                        } else if presentation.show_refresh {
                            heading.spawn(commercial_refresh_icon_button(icons, i18n));
                        }
                    }
                })),
            ));
            if signed_out {
                return;
            }

            let secondary = presentation.secondary_action;
            let quota_action = presentation
                .show_manage_quota
                .then_some(CommercialUiAction::OpenPage(CommercialPageKind::Devices));
            let sign_out = presentation.show_sign_out.then_some(CommercialUiAction::SignOut);
            let actions = [secondary, quota_action, sign_out];
            s.spawn((
                Name::new("commercial_authorization_surface"),
                Node {
                    min_width: Val::ZERO,
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(8.0),
                    ..default()
                },
                children![
                    (
                        Text::new(i18n.t(presentation.title_key)),
                        ui_widget::ui_text_font(16.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                    ),
                    (
                        Text::new(i18n.t(presentation.summary_key)),
                        ui_widget::ui_text_font(13.0),
                        ThemeTextColor(tokens::TEXT_MUTED),
                    ),
                    (
                        Node {
                            flex_wrap: FlexWrap::Wrap,
                            align_items: AlignItems::Center,
                            row_gap: Val::Px(8.0),
                            column_gap: Val::Px(8.0),
                            ..default()
                        },
                        Children::spawn(SpawnWith({
                            let icons = icons.clone();
                            let i18n = i18n.clone();
                            move |buttons: &mut RelatedSpawner<ChildOf>| {
                                if let Some(action) = primary {
                                    buttons.spawn(commercial_action_button(action, true, icons.clone(), i18n.clone()));
                                }
                                for (index, action) in actions.into_iter().enumerate() {
                                    if let Some(action) = action
                                        && Some(action) != primary
                                        && !actions[..index].contains(&Some(action))
                                    {
                                        buttons.spawn(commercial_action_button(
                                            action,
                                            false,
                                            icons.clone(),
                                            i18n.clone(),
                                        ));
                                    }
                                }
                            }
                        })),
                    ),
                ],
            ));
            for note_key in commercial_authorization_footer_note_keys(&view, surface) {
                s.spawn((
                    Text::new(i18n.t(note_key)),
                    (
                        Node {
                            margin: UiRect::top(Val::Px(8.0)),
                            padding: UiRect::horizontal(Val::Px(4.0)),
                            ..default()
                        },
                        TextFont {
                            font_size: bevy::text::FontSize::Px(11.0),
                            ..default()
                        },
                    ),
                    ThemeTextColor(tokens::TEXT_MUTED),
                ));
            }
        })),
    )
}

fn settings_account_action(
    action: CommercialUiAction,
    kind: ui_widget::design_system::ButtonKind,
    icons: &SvgIconsArc,
    i18n: &I18n,
) -> impl Bundle + use<> {
    let icon = match action {
        CommercialUiAction::SignIn => Some(icons.log_in()),
        CommercialUiAction::StartTrial | CommercialUiAction::EnableCurrentDevice => Some(icons.zap()),
        CommercialUiAction::SignOut | CommercialUiAction::RefreshBrowserLogin => None,
        CommercialUiAction::Refresh => Some(icons.refresh_cw()),
        _ => Some(icons.external_link()),
    };
    action_button(action_label(action, i18n), icon, action, kind)
}

fn settings_account_copy(i18n: &I18n, key: &str) -> String {
    i18n.t(match key {
        "settings-commercial-title-founder-subscribed" => "settings-account-title-founder-subscribed",
        "settings-commercial-title-founder-active" => "settings-account-title-founder-active",
        "settings-commercial-title-trial-active" => "settings-account-title-trial-active",
        "settings-commercial-summary-signed-out" => "settings-account-summary-signed-out",
        "settings-commercial-summary-no-subscription" => "settings-account-summary-no-subscription",
        "settings-commercial-summary-activate-device" => "settings-account-summary-activate-device",
        "settings-commercial-summary-quota-full" => "settings-account-summary-quota-full",
        "settings-commercial-summary-login-pending" => "settings-account-summary-login-pending",
        _ => key,
    })
}

fn settings_account_quota(quota: CommercialQuotaPresentation, i18n: &I18n) -> String {
    if let CommercialQuotaPresentation::Known { active, limit } = quota {
        let mut args = FluentArgs::new();
        args.set("active", active);
        args.set("limit", limit);
        i18n.t_args("settings-account-quota-value", &args)
    } else {
        i18n.t("settings-commercial-quota-unavailable")
    }
}

fn settings_account_page(
    view: CommercialAuthorizationView,
    phase: CommercialAuthorizationUiPhase,
    mut presentation: CommercialAuthorizationPresentation,
    icons: SvgIconsArc,
    i18n: I18n,
) -> impl Bundle {
    use ui_widget::design_system::ButtonKind;
    let stable = phase == CommercialAuthorizationUiPhase::Stable;
    let signed_in = view.session == CommercialSessionView::SignedIn;
    let active = view.current_device_enabled;
    if phase == CommercialAuthorizationUiPhase::LoginPending {
        std::mem::swap(&mut presentation.primary_action, &mut presentation.secondary_action);
    }
    let quota_full = signed_in && commercial_device_quota_full(&view);
    if stable && quota_full {
        presentation.primary_action = Some(CommercialUiAction::OpenPage(CommercialPageKind::Devices));
        presentation.secondary_action = None;
    }
    let title_key = if stable && !signed_in && active {
        "settings-commercial-title-signed-out-active"
    } else if stable && quota_full {
        "settings-commercial-title-quota-full"
    } else {
        presentation.title_key
    };
    let summary_key = if phase == CommercialAuthorizationUiPhase::ExternalPending(CommercialPageKind::Entitlements) {
        "settings-account-summary-purchase-pending"
    } else if phase == CommercialAuthorizationUiPhase::ExternalPending(CommercialPageKind::Devices) {
        "settings-account-summary-quota-pending"
    } else if stable && !signed_in && active {
        "settings-commercial-summary-signed-out-active"
    } else {
        presentation.summary_key
    };
    let icon = if phase == CommercialAuthorizationUiPhase::Verifying {
        icons.loader_circle()
    } else if matches!(phase, CommercialAuthorizationUiPhase::ExternalPending(_)) {
        icons.external_link()
    } else if phase == CommercialAuthorizationUiPhase::LoginPending {
        icons.log_in()
    } else if stable && quota_full {
        icons.triangle_alert()
    } else if !signed_in && !active {
        icons.user_round()
    } else {
        icons.shield_check()
    };
    (
        Name::new("settings_account_page"),
        Node {
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            min_width: Val::ZERO,
            row_gap: Val::Px(24.0),
            padding: UiRect::bottom(Val::Px(12.0)),
            flex_shrink: 0.0,
            ..default()
        },
        Children::spawn(SpawnWith(move |page: &mut RelatedSpawner<ChildOf>| {
            page.spawn(super::preference_heading(i18n.t("settings-commercial-heading")));
            page.spawn((
                Name::new("commercial_authorization_surface"),
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(16.0),
                    padding: UiRect::all(Val::Px(20.0)),
                    border_radius: BorderRadius::all(Val::Px(14.0)),
                    flex_shrink: 0.0,
                    ..default()
                },
                crate::ui::viewport::WidthLayout(|node, viewport| {
                    node.padding = UiRect::all(Val::Px(if viewport < crate::ui::viewport::ViewportSize::Small {
                        16.0
                    } else {
                        20.0
                    }));
                }),
                ThemeBackgroundColor(tokens::BG_CARD),
                Children::spawn(SpawnWith({
                    let icons = icons.clone();
                    let i18n = i18n.clone();
                    let presentation = presentation.clone();
                    let view = view.clone();
                    move |card: &mut RelatedSpawner<ChildOf>| {
                        card.spawn((
                            Node {
                                align_items: AlignItems::FlexStart,
                                column_gap: Val::Px(12.0),
                                ..default()
                            },
                            crate::ui::viewport::WidthLayout(|node, viewport| {
                                node.column_gap = Val::Px(if viewport < crate::ui::viewport::ViewportSize::Small {
                                    10.0
                                } else {
                                    12.0
                                });
                            }),
                            children![
                                (
                                    Node {
                                        width: Val::Px(32.0),
                                        height: Val::Px(32.0),
                                        flex_shrink: 0.0,
                                        align_items: AlignItems::Center,
                                        justify_content: JustifyContent::Center,
                                        border_radius: BorderRadius::all(Val::Px(8.0)),
                                        ..default()
                                    },
                                    ThemeBackgroundColor(if stable && active {
                                        tokens::ACCENT_DIM
                                    } else {
                                        tokens::BG_TERTIARY
                                    }),
                                    children![(
                                        icon,
                                        Node {
                                            width: Val::Px(18.0),
                                            height: Val::Px(18.0),
                                            ..default()
                                        },
                                        ThemeTextColor(if stable && active {
                                            tokens::ACCENT
                                        } else {
                                            tokens::TEXT_MUTED
                                        })
                                    )],
                                ),
                                (
                                    Node {
                                        flex_direction: FlexDirection::Column,
                                        flex_grow: 1.0,
                                        min_width: Val::ZERO,
                                        row_gap: Val::Px(4.0),
                                        ..default()
                                    },
                                    Children::spawn(SpawnWith({
                                        let i18n = i18n.clone();
                                        let presentation = presentation.clone();
                                        move |copy: &mut RelatedSpawner<ChildOf>| {
                                            copy.spawn((
                                                Node {
                                                    align_items: AlignItems::Center,
                                                    flex_wrap: FlexWrap::Wrap,
                                                    column_gap: Val::Px(10.0),
                                                    row_gap: Val::Px(6.0),
                                                    ..default()
                                                },
                                                Children::spawn(SpawnWith({
                                                    let i18n = i18n.clone();
                                                    let presentation = presentation.clone();
                                                    move |title: &mut RelatedSpawner<ChildOf>| {
                                                        title.spawn((
                                                            Text::new(settings_account_copy(&i18n, title_key)),
                                                            ui_widget::ui_text_font(20.0)
                                                                .with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                                                            bevy::text::LineHeight::RelativeToFont(1.35),
                                                            crate::ui::viewport::WidthFont(|font, viewport| {
                                                                font.font_size = bevy::text::FontSize::Px(
                                                                    if viewport
                                                                        < crate::ui::viewport::ViewportSize::Small
                                                                    {
                                                                        18.0
                                                                    } else {
                                                                        20.0
                                                                    },
                                                                );
                                                            }),
                                                            ThemeTextColor(tokens::TEXT_PRIMARY),
                                                        ));
                                                        if presentation.trial_days_remaining.is_some() {
                                                            title.spawn((
                                                                Text::new(badge_label(&presentation, &i18n)),
                                                                ui_widget::ui_text_font(10.0),
                                                                Node {
                                                                    padding: UiRect::axes(Val::Px(7.0), Val::Px(1.0)),
                                                                    border_radius: BorderRadius::MAX,
                                                                    ..default()
                                                                },
                                                                ThemeBackgroundColor(tokens::ACCENT_DIM),
                                                                ThemeTextColor(tokens::ACCENT),
                                                            ));
                                                        }
                                                    }
                                                })),
                                            ));
                                            if phase != CommercialAuthorizationUiPhase::Verifying {
                                                copy.spawn((
                                                    Text::new(settings_account_copy(&i18n, summary_key)),
                                                    ui_widget::ui_text_font(14.0),
                                                    bevy::text::LineHeight::RelativeToFont(1.6),
                                                    ThemeTextColor(tokens::TEXT_MUTED),
                                                ));
                                            }
                                        }
                                    })),
                                ),
                            ],
                        ));
                        if presentation.primary_action.is_some() || presentation.secondary_action.is_some() {
                            let action_icons = icons.clone();
                            let action_i18n = i18n.clone();
                            card.spawn((
                                Node {
                                    flex_wrap: FlexWrap::Wrap,
                                    column_gap: Val::Px(8.0),
                                    row_gap: Val::Px(8.0),
                                    align_items: AlignItems::Center,
                                    ..default()
                                },
                                crate::ui::viewport::WidthLayout(|node, viewport| {
                                    if viewport < crate::ui::viewport::ViewportSize::Small {
                                        node.display = Display::Grid;
                                        node.grid_template_columns = vec![RepeatedGridTrack::minmax(
                                            GridTrackRepetition::AutoFit,
                                            MinTrackSizingFunction::Px(152.0),
                                            MaxTrackSizingFunction::Fraction(1.0),
                                        )];
                                    } else {
                                        node.display = Display::Flex;
                                        node.grid_template_columns.clear();
                                    }
                                }),
                                Children::spawn(SpawnWith(move |actions: &mut RelatedSpawner<ChildOf>| {
                                    if let Some(action) = presentation.primary_action {
                                        actions.spawn(settings_account_action(
                                            action,
                                            if action == CommercialUiAction::RefreshBrowserLogin {
                                                ButtonKind::Ghost
                                            } else {
                                                ButtonKind::Primary
                                            },
                                            &action_icons,
                                            &action_i18n,
                                        ));
                                    }
                                    if let Some(action) = presentation.secondary_action {
                                        actions.spawn(settings_account_action(
                                            action,
                                            if action == CommercialUiAction::RefreshBrowserLogin {
                                                ButtonKind::Ghost
                                            } else {
                                                ButtonKind::Secondary
                                            },
                                            &action_icons,
                                            &action_i18n,
                                        ));
                                    }
                                })),
                            ));
                        }
                        for note in
                            commercial_authorization_footer_note_keys(&view, CommercialAuthorizationSurface::Settings)
                        {
                            card.spawn((
                                Text::new(i18n.t(note)),
                                ui_widget::ui_text_font(11.0),
                                bevy::text::LineHeight::RelativeToFont(1.5),
                                ThemeTextColor(tokens::TEXT_MUTED),
                            ));
                        }
                    }
                })),
            ));
            if stable && signed_in {
                page.spawn((
                    Name::new("settings_account_details"),
                    Node {
                        flex_direction: FlexDirection::Column,
                        min_width: Val::ZERO,
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![
                        (
                            Node {
                                flex_wrap: FlexWrap::Wrap,
                                align_items: AlignItems::Center,
                                justify_content: JustifyContent::SpaceBetween,
                                column_gap: Val::Px(12.0),
                                row_gap: Val::Px(4.0),
                                padding: UiRect::horizontal(Val::Px(4.0)),
                                ..default()
                            },
                            children![
                                (
                                    Text::new(i18n.t("settings-commercial-details")),
                                    ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                                    ThemeTextColor(tokens::TEXT_PRIMARY)
                                ),
                                (
                                    ui_widget::design_system::labelled_button(
                                        i18n.t("settings-commercial-action-refresh-account"),
                                        ButtonKind::Ghost,
                                        Some(icons.refresh_cw())
                                    ),
                                    observe(|_: On<TapActivate>, mut commands: Commands| {
                                        commands.trigger(CommercialActionRequested(CommercialUiAction::Refresh));
                                    }),
                                ),
                            ],
                        ),
                        (
                            Node {
                                flex_direction: FlexDirection::Column,
                                padding: UiRect::horizontal(Val::Px(12.0)),
                                border_radius: BorderRadius::all(Val::Px(14.0)),
                                ..default()
                            },
                            ThemeBackgroundColor(tokens::BG_CARD),
                            children![
                                settings_account_detail_row(
                                    icons.user_round(),
                                    i18n.t("settings-commercial-account"),
                                    i18n.t("settings-commercial-account-signed-in"),
                                    Some(CommercialUiAction::SignOut),
                                    &icons,
                                    &i18n
                                ),
                                settings_account_detail_row(
                                    icons.monitor(),
                                    i18n.t("settings-commercial-quota"),
                                    settings_account_quota(presentation.quota, &i18n),
                                    (presentation.show_manage_quota && !quota_full)
                                        .then_some(CommercialUiAction::OpenPage(CommercialPageKind::Devices)),
                                    &icons,
                                    &i18n
                                ),
                            ],
                        ),
                    ],
                ));
            }
        })),
    )
}

fn settings_account_detail_row(
    icon: bevy_resvg::prelude::UiSvg,
    title: String,
    description: String,
    action: Option<CommercialUiAction>,
    icons: &SvgIconsArc,
    i18n: &I18n,
) -> impl Bundle + use<> {
    let action =
        action.map(|action| settings_account_action(action, ui_widget::design_system::ButtonKind::Ghost, icons, i18n));
    (
        Node {
            align_items: AlignItems::Center,
            min_height: Val::Px(64.0),
            column_gap: Val::Px(12.0),
            row_gap: Val::Px(8.0),
            padding: UiRect::vertical(Val::Px(8.0)),
            ..default()
        },
        Children::spawn(SpawnWith(move |row: &mut RelatedSpawner<ChildOf>| {
            row.spawn((
                Node {
                    width: Val::Px(24.0),
                    height: Val::Px(24.0),
                    flex_shrink: 0.0,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    ..default()
                },
                children![(
                    icon,
                    Node {
                        width: Val::Px(18.0),
                        height: Val::Px(18.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_MUTED)
                )],
            ));
            row.spawn((
                Node {
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    min_width: Val::ZERO,
                    row_gap: Val::Px(3.0),
                    ..default()
                },
                children![
                    (
                        Text::new(title),
                        ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::MEDIUM),
                        bevy::text::LineHeight::RelativeToFont(1.45),
                        ThemeTextColor(tokens::TEXT_PRIMARY)
                    ),
                    (
                        Text::new(description),
                        ui_widget::ui_text_font(13.0),
                        bevy::text::LineHeight::RelativeToFont(1.5),
                        ThemeTextColor(tokens::TEXT_MUTED)
                    ),
                ],
            ));
            if let Some(action) = action {
                row.spawn(action);
            }
        })),
    )
}

pub(super) fn commercial_authorization_loading_content(icons: SvgIconsArc, i18n: I18n, failed: bool) -> impl Bundle {
    let action = failed.then_some(CommercialUiAction::Refresh);
    (
        Name::new("settings_commercial_authorization_loading"),
        Node {
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            padding: UiRect::horizontal(Val::Px(24.0)),
            ..default()
        },
        children![
            (
                icons.refresh_cw(),
                Node {
                    width: Val::Px(24.0),
                    height: Val::Px(24.0),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ),
            (
                Text::new(i18n.t(if failed {
                    "settings-commercial-load-failed"
                } else {
                    "settings-commercial-loading"
                })),
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ),
            (
                Node { ..default() },
                Children::spawn(SpawnWith(move |s: &mut RelatedSpawner<ChildOf>| {
                    if let Some(action) = action {
                        s.spawn(settings_account_action(
                            action,
                            ui_widget::design_system::ButtonKind::Primary,
                            &icons,
                            &i18n,
                        ));
                    }
                }))
            )
        ],
    )
}

pub(super) fn activate_commercial_authorization_target(
    world: &mut World,
    owner: Entity,
    surface: CommercialAuthorizationSurface,
) -> CommercialAuthorizationUiEpoch {
    let epoch = world
        .resource_mut::<ActiveCommercialAuthorizationTarget>()
        .activate(owner, surface);
    world
        .resource_mut::<CommercialAuthorizationUiState>()
        .reset_transient(false);
    epoch
}

pub(super) fn deactivate_commercial_authorization_target(world: &mut World, owner: Entity) -> bool {
    let surface = world
        .resource::<ActiveCommercialAuthorizationTarget>()
        .active()
        .filter(|epoch| epoch.owner == owner)
        .map(|epoch| epoch.surface);
    let deactivated = world
        .resource_mut::<ActiveCommercialAuthorizationTarget>()
        .deactivate(owner);
    if deactivated {
        world
            .resource_mut::<CommercialAuthorizationUiState>()
            .reset_transient(surface == Some(CommercialAuthorizationSurface::Onboarding));
    }
    deactivated
}

pub(super) fn cleanup_stale_commercial_authorization_target(
    mut active: ResMut<ActiveCommercialAuthorizationTarget>,
    mut state: ResMut<CommercialAuthorizationUiState>,
    entities: Query<Entity>,
) {
    let Some(epoch) = active.active() else {
        return;
    };
    if entities.get(epoch.owner).is_err() {
        active.deactivate(epoch.owner);
        state.reset_transient(epoch.surface == CommercialAuthorizationSurface::Onboarding);
    }
}

fn resolve_commercial_authorization_target(world: &mut World) -> Option<Entity> {
    if let Some(epoch) = world
        .get_resource::<ActiveCommercialAuthorizationTarget>()
        .and_then(ActiveCommercialAuthorizationTarget::active)
        && world.get_entity(epoch.owner).is_ok()
    {
        return Some(epoch.owner);
    }

    if world.get_resource::<SettingsTab>().copied() != Some(SettingsTab::Account) {
        return None;
    }
    let mut query = world.query_filtered::<Entity, With<SettingsTabContent>>();
    let owner = query.single(world).ok()?;
    activate_commercial_authorization_target(world, owner, CommercialAuthorizationSurface::Settings);
    Some(owner)
}

pub(super) fn render_commercial_authorization_content(world: &mut World) {
    let Some(content_entity) = resolve_commercial_authorization_target(world) else {
        return;
    };
    let state = world
        .get_resource::<CommercialAuthorizationUiState>()
        .cloned()
        .unwrap_or_default();
    let surface = world
        .resource::<ActiveCommercialAuthorizationTarget>()
        .active()
        .filter(|epoch| epoch.owner == content_entity)
        .map(|epoch| epoch.surface)
        .unwrap_or(CommercialAuthorizationSurface::Settings);
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<I18n>().clone();
    let Ok(mut content) = world.get_entity_mut(content_entity) else {
        return;
    };
    content.despawn_children();
    let phase = state.phase();
    if let Some(view) = state.view {
        content.insert(Children::spawn(SpawnWith(move |s: &mut RelatedSpawner<ChildOf>| {
            let mut inner = s.spawn(commercial_authorization_tab_content(view, phase, surface, icons, i18n));
            if surface == CommercialAuthorizationSurface::Settings {
                inner.insert(crate::ui::layout::ShellScrollEnd(16.0));
                let inner = inner.id();
                s.spawn(ui_widget::scrollbar(inner));
            }
        })));
    } else {
        let failed = state.load_state == CommercialAuthorizationLoadState::Failed;
        content.insert(Children::spawn(SpawnWith(move |s: &mut RelatedSpawner<ChildOf>| {
            let mut inner = s.spawn(commercial_authorization_loading_content(icons, i18n, failed));
            if surface == CommercialAuthorizationSurface::Settings {
                inner.insert(crate::ui::layout::ShellScrollEnd(16.0));
                let inner = inner.id();
                s.spawn(ui_widget::scrollbar(inner));
            }
        })));
    }
}

pub(super) fn finish_commercial_reload(
    world: &mut World,
    token: CommercialAuthorizationRequestToken,
    mode: CommercialAuthorizationReloadMode,
    result: anyhow::Result<(CommercialAuthorizationView, CommercialCurrentLoginState)>,
) {
    let active_epoch = world
        .get_resource::<ActiveCommercialAuthorizationTarget>()
        .and_then(ActiveCommercialAuthorizationTarget::active);
    let Some(mut state) = world.get_resource_mut::<CommercialAuthorizationUiState>() else {
        return;
    };
    let (disposition, failed) = match result {
        Ok(result) => {
            let disposition = match mode {
                CommercialAuthorizationReloadMode::CachedProjection => {
                    state.finish_cached_reload(token, active_epoch, Ok(result))
                }
                CommercialAuthorizationReloadMode::AuthorityRefresh => {
                    state.finish_reload(token, active_epoch, Ok(result.0))
                }
            };
            (disposition, false)
        }
        Err(error) => {
            let disposition = match mode {
                CommercialAuthorizationReloadMode::CachedProjection => {
                    state.finish_cached_reload(token, active_epoch, Err(()))
                }
                CommercialAuthorizationReloadMode::AuthorityRefresh => {
                    state.finish_reload(token, active_epoch, Err(()))
                }
            };
            if disposition == CommercialAuthorizationCompletionDisposition::Applied {
                warn!(error = %error, "Settings Account: commercial authorization load failed");
            }
            (
                disposition,
                disposition == CommercialAuthorizationCompletionDisposition::Applied,
            )
        }
    };
    drop(state);
    if !disposition.should_render() {
        return;
    }
    if failed {
        world.commands().trigger(WarningEvent {
            i18n_key: "settings-commercial-load-failed".into(),
            args: Default::default(),
        });
    }
    render_commercial_authorization_content(world);
}

pub(super) fn on_reload_commercial_authorization(
    event: On<ReloadCommercialAuthorization>,
    mut commands: Commands,
    mut state: ResMut<CommercialAuthorizationUiState>,
    active: Res<ActiveCommercialAuthorizationTarget>,
) {
    if event.mode == CommercialAuthorizationReloadMode::AuthorityRefresh
        && state.phase() == CommercialAuthorizationUiPhase::LoginPending
    {
        return;
    }
    let Some(epoch) = active.active() else {
        return;
    };
    let Some(token) = state.begin_reload(epoch) else {
        return;
    };
    commands.queue(render_commercial_authorization_content);
    let mode = event.mode;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = match mode {
            CommercialAuthorizationReloadMode::CachedProjection => {
                let (authorization, current_login) =
                    tokio::join!(ivk.get_commercial_authorization(), ivk.get_current_commercial_login());
                match (authorization, current_login) {
                    (Ok(authorization), Ok(current_login)) => Ok((authorization, current_login)),
                    (Err(error), _) | (_, Err(error)) => Err(error),
                }
            }
            CommercialAuthorizationReloadMode::AuthorityRefresh => ivk
                .refresh_commercial_authorization()
                .await
                .map(|authorization| (authorization, CommercialCurrentLoginState::Idle)),
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish_commercial_reload(world, token, mode, result));
        Ok(cq)
    }));
}

fn commercial_login_failure_kind(error: &anyhow::Error) -> CommercialLoginFailureKind {
    if error.to_string().contains("OIDC callback timed out") {
        CommercialLoginFailureKind::Expired
    } else {
        CommercialLoginFailureKind::Failed
    }
}

fn finish_commercial_login_start(
    world: &mut World,
    token: CommercialAuthorizationRequestToken,
    result: anyhow::Result<CommercialLoginStartOutcome>,
) {
    let active_epoch = world
        .get_resource::<ActiveCommercialAuthorizationTarget>()
        .and_then(ActiveCommercialAuthorizationTarget::active);
    let Some(mut state) = world.get_resource_mut::<CommercialAuthorizationUiState>() else {
        return;
    };
    let completion = match result {
        Ok(outcome) => state.finish_login_start(token, active_epoch, Ok(outcome)),
        Err(error) => {
            let completion = state.finish_login_start(token, active_epoch, Err(commercial_login_failure_kind(&error)));
            if completion.disposition == CommercialAuthorizationCompletionDisposition::Applied {
                warn!(error = %error, "Settings Account: commercial platform login failed");
            }
            completion
        }
    };
    drop(state);
    if !completion.disposition.should_render() {
        return;
    }
    if let Some(i18n_key) = completion.feedback {
        world.commands().trigger(WarningEvent {
            i18n_key: i18n_key.into(),
            args: Default::default(),
        });
    }
    render_commercial_authorization_content(world);
}

pub(super) fn on_commercial_authorization_changed(
    event: On<CommercialAuthorizationChanged>,
    mut commands: Commands,
    mut state: ResMut<CommercialAuthorizationUiState>,
    mut active: ResMut<ActiveCommercialAuthorizationTarget>,
) {
    active.advance_for_emit();
    state.apply_emit(event.0.clone());
    commands.queue(render_commercial_authorization_content);
}

pub(super) fn finish_commercial_action(
    world: &mut World,
    token: CommercialAuthorizationRequestToken,
    result: anyhow::Result<CommercialAuthorizationMutationOutcome>,
) {
    let active_epoch = world
        .get_resource::<ActiveCommercialAuthorizationTarget>()
        .and_then(ActiveCommercialAuthorizationTarget::active);
    let Some(mut state) = world.get_resource_mut::<CommercialAuthorizationUiState>() else {
        return;
    };
    let completion = match result {
        Ok(outcome) => state.finish_mutation_outcome(token, active_epoch, outcome),
        Err(error) => {
            let disposition = state.complete_action(token, active_epoch);
            let feedback = if disposition == CommercialAuthorizationCompletionDisposition::Applied {
                warn!(error = %error, "Settings Account: commercial authorization action failed");
                state.phase = Some(CommercialAuthorizationUiPhase::Stable);
                state.load_state = CommercialAuthorizationLoadState::Ready;
                Some("settings-commercial-action-failed")
            } else {
                None
            };
            CommercialAuthorizationCompletion::new(disposition, feedback)
        }
    };
    drop(state);
    if !completion.disposition.should_render() {
        return;
    }
    if let Some(i18n_key) = completion.feedback {
        world.commands().trigger(WarningEvent {
            i18n_key: i18n_key.into(),
            args: Default::default(),
        });
    }
    render_commercial_authorization_content(world);
}

fn start_commercial_mutation(
    action: CommercialUiAction,
    commands: &mut Commands,
    state: &mut CommercialAuthorizationUiState,
    epoch: CommercialAuthorizationUiEpoch,
) {
    let Some(token) = state.begin_action(epoch, Some(CommercialAuthorizationUiPhase::Verifying)) else {
        return;
    };
    commands.queue(render_commercial_authorization_content);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = match action {
            CommercialUiAction::SignOut => ivk
                .logout_commercial_platform_session()
                .await
                .map(|authorization| CommercialAuthorizationMutationOutcome::Complete { authorization }),
            CommercialUiAction::StartTrial => ivk.start_commercial_trial().await,
            CommercialUiAction::EnableCurrentDevice => ivk.enable_commercial_current_device().await,
            _ => unreachable!("only commercial mutations reach this helper"),
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish_commercial_action(world, token, result));
        Ok(cq)
    }));
}

fn start_commercial_login(
    intent: CommercialBrowserLoginIntent,
    commands: &mut Commands,
    state: &mut CommercialAuthorizationUiState,
    epoch: CommercialAuthorizationUiEpoch,
) {
    let Some(token) = state.begin_login(epoch) else {
        return;
    };
    commands.queue(render_commercial_authorization_content);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.start_commercial_login(StartCommercialLoginInvoke { intent }).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish_commercial_login_start(world, token, result));
        Ok(cq)
    }));
}

fn start_commercial_login_control(
    action: CommercialUiAction,
    commands: &mut Commands,
    state: &mut CommercialAuthorizationUiState,
    epoch: CommercialAuthorizationUiEpoch,
) {
    let Some(token) = state.begin_login_control(epoch) else {
        return;
    };
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();
        match action {
            CommercialUiAction::RefreshBrowserLogin => {
                let result = ivk.refresh_current_commercial_login().await;
                cq.push(move |world: &mut World| {
                    let active_epoch = world
                        .get_resource::<ActiveCommercialAuthorizationTarget>()
                        .and_then(ActiveCommercialAuthorizationTarget::active);
                    let Some(mut state) = world.get_resource_mut::<CommercialAuthorizationUiState>() else {
                        return;
                    };
                    let completion = match result {
                        Ok(outcome) => state.finish_login_refresh(token, active_epoch, Ok(outcome)),
                        Err(error) => {
                            let completion = state.finish_login_refresh(token, active_epoch, Err(()));
                            if completion.disposition == CommercialAuthorizationCompletionDisposition::Applied {
                                warn!(error = %error, "Settings Account: failed to refresh current commercial login");
                            }
                            completion
                        }
                    };
                    drop(state);
                    if !completion.disposition.should_render() {
                        return;
                    }
                    if let Some(i18n_key) = completion.feedback {
                        world.commands().trigger(WarningEvent {
                            i18n_key: i18n_key.into(),
                            args: Default::default(),
                        });
                    }
                    render_commercial_authorization_content(world);
                });
            }
            CommercialUiAction::ReopenBrowserLogin => {
                let result = ivk.reopen_current_commercial_login().await;
                cq.push(move |world: &mut World| {
                    let active_epoch = world
                        .get_resource::<ActiveCommercialAuthorizationTarget>()
                        .and_then(ActiveCommercialAuthorizationTarget::active);
                    let Some(mut state) = world.get_resource_mut::<CommercialAuthorizationUiState>() else {
                        return;
                    };
                    let (completion, error) = match result {
                        Ok(()) => (state.finish_login_reopen(token, active_epoch, Ok(())), None),
                        Err(error) => (state.finish_login_reopen(token, active_epoch, Err(())), Some(error)),
                    };
                    if completion.disposition == CommercialAuthorizationCompletionDisposition::Applied
                        && let Some(error) = error
                    {
                        warn!(error = %error, "Settings Account: failed to reopen current commercial login");
                    }
                    drop(state);
                    if !completion.disposition.should_render() {
                        return;
                    }
                    if let Some(i18n_key) = completion.feedback {
                        world.commands().trigger(WarningEvent {
                            i18n_key: i18n_key.into(),
                            args: Default::default(),
                        });
                    }
                    render_commercial_authorization_content(world);
                });
            }
            _ => unreachable!("only browser-login controls reach this helper"),
        }
        Ok(cq)
    }));
}

fn start_open_commercial_page(
    action: CommercialUiAction,
    page: CommercialPageKind,
    commands: &mut Commands,
    state: &mut CommercialAuthorizationUiState,
    epoch: CommercialAuthorizationUiEpoch,
) {
    let was_reopen = matches!(action, CommercialUiAction::Reopen(_));
    let Some(token) = state.begin_action(
        epoch,
        (!was_reopen).then_some(CommercialAuthorizationUiPhase::Verifying),
    ) else {
        return;
    };
    if !was_reopen {
        commands.queue(render_commercial_authorization_content);
    }
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.open_commercial_page(OpenCommercialPageInvoke { page }).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let active_epoch = world
                .get_resource::<ActiveCommercialAuthorizationTarget>()
                .and_then(ActiveCommercialAuthorizationTarget::active);
            let Some(mut state) = world.get_resource_mut::<CommercialAuthorizationUiState>() else {
                return;
            };
            let disposition = state.complete_action(token, active_epoch);
            if disposition == CommercialAuthorizationCompletionDisposition::Ignored {
                return;
            }
            if disposition == CommercialAuthorizationCompletionDisposition::CleanedStale {
                drop(state);
                render_commercial_authorization_content(world);
                return;
            }
            let mut failed = false;
            match result {
                Ok(()) if matches!(page, CommercialPageKind::Entitlements | CommercialPageKind::Devices) => {
                    state.phase = Some(CommercialAuthorizationUiPhase::ExternalPending(page));
                }
                Ok(()) => {
                    state.phase = Some(CommercialAuthorizationUiPhase::Stable);
                }
                Err(error) => {
                    warn!(error = %error, ?page, "Settings Account: failed to open commercial page");
                    state.phase = Some(CommercialAuthorizationUiPhase::Stable);
                    failed = true;
                }
            }
            drop(state);
            if failed {
                world.commands().trigger(WarningEvent {
                    i18n_key: "settings-commercial-open-page-failed".into(),
                    args: Default::default(),
                });
            }
            render_commercial_authorization_content(world);
        });
        Ok(cq)
    }));
}

pub(super) fn on_commercial_action_requested(
    event: On<CommercialActionRequested>,
    mut commands: Commands,
    mut state: ResMut<CommercialAuthorizationUiState>,
    active: Res<ActiveCommercialAuthorizationTarget>,
) {
    let Some(epoch) = active.active() else {
        return;
    };
    if state.phase() == CommercialAuthorizationUiPhase::LoginPending {
        match event.0 {
            action @ (CommercialUiAction::RefreshBrowserLogin | CommercialUiAction::ReopenBrowserLogin) => {
                start_commercial_login_control(action, &mut commands, &mut state, epoch);
            }
            _ => {}
        }
        return;
    }
    match event.0 {
        CommercialUiAction::Refresh => {
            let mode = commercial_authorization_reload_mode(event.0)
                .expect("Refresh is the only commercial action mapped to a reload");
            commands.trigger(ReloadCommercialAuthorization { mode });
        }
        CommercialUiAction::SignIn => {
            let intent = if epoch.surface == CommercialAuthorizationSurface::Onboarding {
                CommercialBrowserLoginIntent::SignInAndActivate
            } else {
                CommercialBrowserLoginIntent::SignIn
            };
            start_commercial_login(intent, &mut commands, &mut state, epoch)
        }
        action @ (CommercialUiAction::SignOut
        | CommercialUiAction::StartTrial
        | CommercialUiAction::EnableCurrentDevice) => {
            start_commercial_mutation(action, &mut commands, &mut state, epoch);
        }
        action @ CommercialUiAction::OpenPage(page) | action @ CommercialUiAction::Reopen(page) => {
            start_open_commercial_page(action, page, &mut commands, &mut state, epoch);
        }
        CommercialUiAction::RefreshBrowserLogin | CommercialUiAction::ReopenBrowserLogin => {}
    }
}

pub(super) fn open_account_tab_with_commercial_gate_feedback(commands: &mut Commands) {
    commands.trigger(WarningEvent {
        i18n_key: "settings-network-candidate-commercial-required".into(),
        args: Default::default(),
    });
    commands.trigger(OpenSettingsCategory(SettingsTab::Account));
}
