//! Setup wizard action helpers.
//!
//! Each function in this module represents a single user-initiated setup action.
//! They return Bevy CommandQueue closures so they can be used with `AsyncTask`.

use bevy::ecs::world::CommandQueue;
use bevy::prelude::*;
use lianyin_share::structs::{
    bootstrap::{
        BootstrapClient, BootstrapResponse, SetupPermissionDecision, SetupPermissionEffectiveStatus,
        SetupPermissionKind, SetupSnapshot,
    },
    lifecycle::{
        BlockingErrorOrigin, BlockingErrorStage, BlockingStartupError, BlockingStartupErrorKind, SetupPhase,
        StartupRecoveryAction,
    },
};
use tracing::{error, info, warn};

use crate::i18n::{LOCALES, resolve_locale};
use crate::lifecycle::{BlockingStartupErrorChanged, GuiLifecycleState, SetupPhaseResource};
use crate::ui::view::setup::state::SetupWizardState;

// ─── LoadSnapshot ────────────────────────────────────────────

/// Load the full setup snapshot from the bootstrap backend and populate wizard state.
pub fn load_snapshot_action(client: BootstrapClient) -> impl FnOnce(&mut Commands) {
    move |commands: &mut Commands| {
        commands.trigger(crate::plugin::AsyncTask::spawn(move |_ivk| {
            let client = client.clone();
            Box::pin(async move {
                let mut cq = CommandQueue::default();
                match client.load_snapshot().await {
                    Ok(snapshot) => {
                        info!(
                            state = ?snapshot.setup_state.progress,
                            lang = ?snapshot.language,
                            "Setup snapshot loaded"
                        );
                        cq.push(move |world: &mut World| {
                            populate_state_from_snapshot(world, snapshot);
                        });
                    }
                    Err(err) => {
                        error!(%err, "Failed to load setup snapshot");
                    }
                }
                Ok(cq)
            })
        }));
    }
}

fn populate_state_from_snapshot(world: &mut World, snapshot: SetupSnapshot) {
    let system_locale = sys_locale::get_locale().unwrap_or_default();
    let language = resolve_setup_language(snapshot.language.as_deref(), &system_locale);
    let display_name = snapshot.display_name.clone();
    let permission_records = snapshot
        .permissions
        .iter()
        .map(|permission| {
            let mut permission = permission.clone();
            if permission.effective_status == SetupPermissionEffectiveStatus::Pending {
                permission.effective_status = SetupPermissionEffectiveStatus::RequestFailed;
                permission.pending_android_request_id = None;
            }
            (permission.kind, permission)
        })
        .collect();
    let mut state = world.resource_mut::<SetupWizardState>();
    state.snapshot = Some(snapshot);
    state.language = Some(language.clone());
    state.display_name = display_name;
    state.permission_records = permission_records;
    drop(state);

    world.insert_resource(crate::i18n::build_i18n(&language));
}

fn resolve_setup_language(snapshot_language: Option<&str>, system_locale: &str) -> String {
    if let Some(language) = snapshot_language
        && LOCALES.iter().any(|entry| entry.code == language)
    {
        return language.to_string();
    }

    resolve_locale(system_locale).to_string()
}

#[cfg(test)]
mod tests {
    use super::resolve_setup_language;

    #[test]
    fn setup_language_uses_snapshot_language_when_supported() {
        assert_eq!(resolve_setup_language(Some("zh-CN"), "en-US"), "zh-CN");
        assert_eq!(resolve_setup_language(Some("en"), "zh-CN"), "en");
    }

    #[test]
    fn setup_language_falls_back_to_system_locale_when_snapshot_missing_or_unknown() {
        assert_eq!(resolve_setup_language(None, "zh-TW"), "zh-CN");
        assert_eq!(resolve_setup_language(Some("en-US"), "zh-CN"), "zh-CN");
        assert_eq!(resolve_setup_language(None, "fr-FR"), "en");
    }
}

fn handle_finish_and_activate_response(cq: &mut CommandQueue, response: BootstrapResponse, batch_gen: u64) {
    match response {
        BootstrapResponse::ActivationSubmitted => {
            info!("Activation submitted");
            cq.push(move |world: &mut World| {
                super::clear_setup_submission_gate(world);
                let mut setup = world.resource_mut::<SetupPhaseResource>();
                setup.phase = SetupPhase::Activating;
                setup.generation = batch_gen;
                if world.resource::<State<GuiLifecycleState>>().get() == &GuiLifecycleState::SetupHost {
                    let mut next = world.resource_mut::<NextState<GuiLifecycleState>>();
                    if matches!(*next, NextState::Unchanged) {
                        next.set(GuiLifecycleState::StartupPending);
                    }
                }
            });
        }
        BootstrapResponse::LicenseAcceptanceRequired { required_version } => {
            cq.push(move |world: &mut World| {
                super::clear_setup_submission_gate(world);
                let mut setup = world.resource_mut::<SetupPhaseResource>();
                setup.phase = SetupPhase::Ready;
                let mut args = std::collections::HashMap::new();
                args.insert("version".to_string(), required_version);
                world.trigger(crate::ui::view::setup::WarningEvent {
                    i18n_key: "setup-license-required".into(),
                    args,
                });
            });
        }
        BootstrapResponse::SetupSubmitFailed {
            reason,
            technical_message,
        } => {
            error!(?reason, %technical_message, "Setup submit failed");
            cq.push(move |world: &mut World| {
                super::clear_setup_submission_gate(world);
                world.trigger(BlockingStartupErrorChanged {
                    error: BlockingStartupError {
                        origin: BlockingErrorOrigin::SetupActivation { generation: batch_gen },
                        stage: BlockingErrorStage::SetupSubmit,
                        kind: BlockingStartupErrorKind::SetupSubmitFailed { reason },
                        technical_message,
                        recovery_actions: vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit],
                    },
                });
            });
        }
        other => {
            warn!(?other, "Unexpected FinishAndActivate response");
            cq.push(report_setup_submit_failure);
        }
    }
}

fn report_setup_submit_failure(world: &mut World) {
    super::clear_setup_submission_gate(world);
    world.trigger(crate::ui::ui_event::WarningEvent {
        i18n_key: "setup-activation-error".into(),
        args: Default::default(),
    });
}

// ─── First run submission ──

pub(super) fn submit_initial_setup_action(
    client: BootstrapClient,
    name: String,
    language: Option<String>,
    generation: u64,
    accepted_license_version: String,
) -> impl FnOnce(&mut Commands) {
    move |commands| {
        commands.trigger(crate::plugin::AsyncTask::spawn(move |_| async move {
            let result = async {
                client.set_display_name(name).await?;
                if let Some(language) = language {
                    client.set_language(language).await?;
                }
                #[cfg(not(any(target_os = "ios", target_os = "android")))]
                client
                    .save_permission_decision(SetupPermissionKind::LocalNetwork, SetupPermissionDecision::NotRequired)
                    .await?;
                client.save_sharing_preference(true).await?;
                client
                    .finish_and_activate_response(Some(accepted_license_version))
                    .await
            }
            .await;
            let mut queue = CommandQueue::default();
            match result {
                Ok(response) => handle_finish_and_activate_response(&mut queue, response, generation),
                Err(error) => {
                    warn!(%error, "Failed to submit initialization");
                    queue.push(report_setup_submit_failure);
                }
            }
            Ok(queue)
        }));
    }
}
