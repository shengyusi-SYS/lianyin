//! Android setup permission bridge.
//!
//! Receives JNI callbacks (via `lianyin_device_name` globals) from `MainActivity`
//! permission results, checks generation for deduplication, updates
//! `AndroidPermissionUiState`, and persists decisions via `SavePermissionDecision`.
//!
//! The bridge is only compiled on Android targets; other platforms get a no-op stub.

use bevy::prelude::*;

use super::state::SetupWizardState;

#[cfg(target_os = "android")]
use super::state::{AndroidSetupPermissionRequest, AndroidSetupPermissionResult};
#[cfg(target_os = "android")]
use crate::{BootstrapClientResource, plugin::AsyncTask};
#[cfg(target_os = "android")]
use lianyin_share::structs::bootstrap::{
    SetupPermissionEffectiveStatus, SetupPermissionKind, SetupPermissionState, SetupPlatformPermissionStatus,
};
#[cfg(target_os = "android")]
use tracing::{info, warn};

// ─── Plugin ──────────────────────────────────────────────────

pub struct AndroidSetupPermissionPlugin;

impl Plugin for AndroidSetupPermissionPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, poll_jni_permission_results);
    }
}

// ─── JNI Result Polling ──────────────────────────────────────

/// Poll the `lianyin_device_name` globals for pending JNI permission results
/// and device name suggestions, then update `SetupWizardState`.
#[cfg(target_os = "android")]
fn poll_jni_permission_results(
    mut state: ResMut<SetupWizardState>,
    bootstrap: Option<Res<BootstrapClientResource>>,
    library_permission: Option<Res<super::super::content_actions::PendingLibraryPermission>>,
    mut commands: Commands,
) {
    // Check for setup permission result
    if let Some((request_id, result_code, generation)) = lianyin_device_name::take_setup_permission_result() {
        if request_id == super::super::content_actions::LIBRARY_STORAGE_REQUEST {
            if let Some(pending) = library_permission {
                commands.remove_resource::<super::super::content_actions::PendingLibraryPermission>();
                if result_code == 0 && generation == state.android_permissions.activity_generation {
                    commands.trigger(pending.0);
                }
            }
            return;
        }
        let Some(parsed) = parse_android_request_id(&request_id) else {
            warn!(request_id, "Unknown setup permission request id from JNI");
            return;
        };
        let request = match parsed.kind {
            SetupPermissionKind::MediaNotifications => AndroidSetupPermissionRequest::Notifications,
            SetupPermissionKind::LocalNetwork => AndroidSetupPermissionRequest::LocalNetwork,
            SetupPermissionKind::DeviceNameSuggestion => AndroidSetupPermissionRequest::DeviceNameSuggestion,
            SetupPermissionKind::BluetoothConnect => AndroidSetupPermissionRequest::LocalNetwork,
            SetupPermissionKind::Storage => AndroidSetupPermissionRequest::LocalNetwork,
        };

        let platform_status = match result_code {
            0 => SetupPlatformPermissionStatus::Granted,
            1 => SetupPlatformPermissionStatus::Denied,
            _ => SetupPlatformPermissionStatus::Unavailable,
        };

        let result = match platform_status {
            SetupPlatformPermissionStatus::Granted | SetupPlatformPermissionStatus::NotRequired => {
                AndroidSetupPermissionResult::Granted { generation }
            }
            SetupPlatformPermissionStatus::Denied => AndroidSetupPermissionResult::Denied { generation },
            SetupPlatformPermissionStatus::Unavailable | SetupPlatformPermissionStatus::Unknown => {
                AndroidSetupPermissionResult::Unavailable { generation }
            }
        };

        if parsed.kind == SetupPermissionKind::DeviceNameSuggestion
            && generation == state.android_permissions.activity_generation
            && result_code != 0
        {
            state.pending_identity_name = None;
        }
        let perm_state = &mut state.android_permissions;
        if generation != perm_state.activity_generation {
            warn!(
                generation,
                activity_gen = perm_state.activity_generation,
                "Stale Android permission result from JNI, discarding"
            );
            return;
        }

        info!(?request, ?result, "Android permission result from JNI");
        perm_state.last_result = Some(result);
        perm_state.pending = None;
        let record = state
            .permission_records
            .entry(parsed.kind)
            .or_insert_with(|| SetupPermissionState::new(parsed.kind, parsed.setup_session_id.clone()));
        record.platform_status = platform_status;
        record.request_generation = parsed.request_generation;
        record.pending_android_request_id = None;
        record.effective_status = match platform_status {
            SetupPlatformPermissionStatus::Granted | SetupPlatformPermissionStatus::NotRequired => {
                SetupPermissionEffectiveStatus::Satisfied
            }
            SetupPlatformPermissionStatus::Denied => SetupPermissionEffectiveStatus::BlockedBySystem,
            SetupPlatformPermissionStatus::Unavailable => SetupPermissionEffectiveStatus::Unavailable,
            SetupPlatformPermissionStatus::Unknown => SetupPermissionEffectiveStatus::RequestFailed,
        };
        if let Some(client) = bootstrap.as_ref().map(|resource| resource.0.clone()) {
            let setup_session_id = parsed.setup_session_id;
            let request_generation = parsed.request_generation;
            let kind = parsed.kind;
            commands.trigger(AsyncTask::spawn(move |_ivk| async move {
                client
                    .submit_platform_permission_result(kind, setup_session_id, request_generation, platform_status)
                    .await?;
                Ok(bevy::ecs::world::CommandQueue::default())
            }));
        }
    }

    // Check for device name suggestion
    if let Some((device_name, generation)) = lianyin_device_name::take_setup_device_name_suggestion() {
        if generation == state.android_permissions.activity_generation && !device_name.is_empty() {
            commands.queue(move |world: &mut World| {
                super::apply_identity_name_suggestion(world, device_name);
            });
        }
    }
}

#[cfg(target_os = "android")]
struct ParsedAndroidRequestId {
    kind: SetupPermissionKind,
    setup_session_id: String,
    request_generation: u64,
}

#[cfg(target_os = "android")]
fn parse_android_request_id(request_id: &str) -> Option<ParsedAndroidRequestId> {
    let mut parts = request_id.split(':');
    let kind = match parts.next()? {
        "notifications" | "media_notifications" => SetupPermissionKind::MediaNotifications,
        "local_network" => SetupPermissionKind::LocalNetwork,
        "bluetooth_connect" => SetupPermissionKind::BluetoothConnect,
        "storage" => SetupPermissionKind::Storage,
        "device_name_suggestion" => SetupPermissionKind::DeviceNameSuggestion,
        _ => {
            return None;
        }
    };
    let setup_session_id = parts.next()?.to_string();
    let request_generation = parts.next()?.parse().ok()?;
    Some(ParsedAndroidRequestId {
        kind,
        setup_session_id,
        request_generation,
    })
}

/// Non-Android stub.
#[cfg(not(target_os = "android"))]
fn poll_jni_permission_results(_state: ResMut<SetupWizardState>) {
    // No-op on non-Android platforms
}
