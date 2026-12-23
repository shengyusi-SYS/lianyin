//! Setup wizard UI state types.
//!
//! Defines the Bevy Resource that drives the setup wizard frontend,
//! including step progression, snapshot data, and Android permission bridge state.

use std::collections::HashMap;

use bevy::prelude::*;
use lianyin_share::structs::bootstrap::{SetupPermissionKind, SetupPermissionState, SetupSnapshot};

// ─── SetupWizardState ────────────────────────────────────────

/// Central Bevy Resource for setup wizard UI state.
#[derive(Resource, Debug, Clone)]
pub struct SetupWizardState {
    /// Snapshot loaded from business truth on entry.
    pub snapshot: Option<SetupSnapshot>,
    /// Selected language code (None = system default).
    pub language: Option<String>,
    /// Device display name candidate.
    pub display_name: String,
    /// Session-only: do not repeat automatic naming after reentry or a locale rebuild.
    pub identity_name_attempted: bool,
    /// Input owner and text at request time; late suggestions must not overwrite edits.
    pub pending_identity_name: Option<(Entity, String)>,
    /// Android permission bridge UI state.
    pub android_permissions: AndroidPermissionUiState,
    /// Full setup permission records keyed by permission kind.
    pub permission_records: HashMap<SetupPermissionKind, SetupPermissionState>,
}

impl Default for SetupWizardState {
    fn default() -> Self {
        Self {
            snapshot: None,
            language: None,
            display_name: String::new(),
            identity_name_attempted: false,
            pending_identity_name: None,
            android_permissions: AndroidPermissionUiState::default(),
            permission_records: HashMap::new(),
        }
    }
}

// ─── AndroidPermissionUiState ────────────────────────────────

/// Android permission bridge UI state, updated by JNI callbacks.
#[derive(Debug, Clone, Default)]
pub struct AndroidPermissionUiState {
    /// Current Activity generation for callback deduplication.
    pub activity_generation: u64,
    /// The permission request currently pending.
    pub pending: Option<AndroidSetupPermissionRequest>,
    /// The result of the most recent permission request.
    pub last_result: Option<AndroidSetupPermissionResult>,
}

// ─── AndroidSetupPermissionRequest ───────────────────────────

/// Individual Android permission request types for the setup wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidSetupPermissionRequest {
    /// Request local network / bluetooth permission (Android 12+ BLUETOOTH_CONNECT).
    LocalNetwork,
    /// Request device name suggestion via BluetoothAdapter.getName().
    DeviceNameSuggestion,
    /// Request notification permission (Android 13+ POST_NOTIFICATIONS).
    Notifications,
}

// ─── AndroidSetupPermissionResult ────────────────────────────

/// Result of an Android permission request, received via JNI callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidSetupPermissionResult {
    /// Permission was granted.
    Granted {
        /// Activity generation at callback time.
        generation: u64,
    },
    /// Permission was denied by the user.
    Denied {
        /// Activity generation at callback time.
        generation: u64,
    },
    /// Permission system is unavailable (e.g., too-old Android version).
    Unavailable {
        /// Activity generation at callback time.
        generation: u64,
    },
}
