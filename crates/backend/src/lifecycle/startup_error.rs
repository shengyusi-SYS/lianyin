use lianyin_share::structs::bootstrap::SetupPermissionKind;
use lianyin_share::structs::lifecycle::{
    ActivationRuntimeFailureComponent, BlockingErrorOrigin, BlockingErrorStage, BlockingStartupError,
    BlockingStartupErrorKind, NetworkStartupFailureReason, NetworkStartupOperation, SetupSubmitFailureReason,
    StartupRecoveryAction,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivationOrigin {
    Setup,
    CompletedSetup,
}

impl ActivationOrigin {
    fn into_blocking_origin(self, generation: u64) -> BlockingErrorOrigin {
        match self {
            Self::Setup => BlockingErrorOrigin::SetupActivation { generation },
            Self::CompletedSetup => BlockingErrorOrigin::CompletedSetupActivation { generation },
        }
    }
}

pub fn storage_open_failed(technical_message: String) -> BlockingStartupError {
    BlockingStartupError {
        origin: BlockingErrorOrigin::ProcessStartup,
        stage: BlockingErrorStage::StorageOpen,
        kind: BlockingStartupErrorKind::StorageOpenFailed,
        technical_message,
        recovery_actions: vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit],
    }
}

pub fn existing_instance_unreachable(technical_message: String) -> BlockingStartupError {
    instance_coordination_error(BlockingStartupErrorKind::ExistingInstanceUnreachable, technical_message)
}

pub fn existing_instance_activation_failed(technical_message: String) -> BlockingStartupError {
    instance_coordination_error(
        BlockingStartupErrorKind::ExistingInstanceActivationFailed,
        technical_message,
    )
}

pub fn instance_lock_unavailable(technical_message: String) -> BlockingStartupError {
    instance_coordination_error(BlockingStartupErrorKind::InstanceLockUnavailable, technical_message)
}

pub fn instance_lock_io_failed(technical_message: String) -> BlockingStartupError {
    instance_coordination_error(BlockingStartupErrorKind::InstanceLockIoFailed, technical_message)
}

pub fn control_socket_unavailable(technical_message: String) -> BlockingStartupError {
    instance_coordination_error(BlockingStartupErrorKind::ControlSocketUnavailable, technical_message)
}

pub fn control_socket_protocol_mismatch(technical_message: String) -> BlockingStartupError {
    instance_coordination_error(
        BlockingStartupErrorKind::ControlSocketProtocolMismatch,
        technical_message,
    )
}

pub fn storage_permission_missing(
    missing: Vec<SetupPermissionKind>,
    technical_message: String,
) -> BlockingStartupError {
    runtime_permissions_missing(BlockingErrorOrigin::ProcessStartup, missing, technical_message)
}

pub fn setup_submit_failed(
    reason: SetupSubmitFailureReason,
    technical_message: String,
    generation: u64,
) -> BlockingStartupError {
    BlockingStartupError {
        origin: BlockingErrorOrigin::SetupActivation { generation },
        stage: BlockingErrorStage::SetupSubmit,
        kind: BlockingStartupErrorKind::SetupSubmitFailed { reason },
        technical_message,
        recovery_actions: vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit],
    }
}

pub fn activation_runtime_failed(
    origin: ActivationOrigin,
    generation: u64,
    component: ActivationRuntimeFailureComponent,
    technical_message: String,
) -> BlockingStartupError {
    BlockingStartupError {
        origin: origin.into_blocking_origin(generation),
        stage: BlockingErrorStage::ActivationRuntime,
        kind: BlockingStartupErrorKind::ActivationRuntimeFailed { component },
        technical_message,
        recovery_actions: vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit],
    }
}

pub fn required_runtime_permissions_missing(
    origin: ActivationOrigin,
    generation: u64,
    missing: Vec<SetupPermissionKind>,
    technical_message: String,
) -> BlockingStartupError {
    runtime_permissions_missing(origin.into_blocking_origin(generation), missing, technical_message)
}

pub fn network_startup_failed(
    origin: ActivationOrigin,
    generation: u64,
    operation: NetworkStartupOperation,
    port: Option<u16>,
    reason: NetworkStartupFailureReason,
    technical_message: String,
) -> BlockingStartupError {
    let recovery_actions = match reason {
        NetworkStartupFailureReason::PortInUse { .. }
        | NetworkStartupFailureReason::PortPermissionDenied { .. }
        | NetworkStartupFailureReason::PortInvalidConfig => vec![
            StartupRecoveryAction::EditPort,
            StartupRecoveryAction::Retry,
            StartupRecoveryAction::Exit,
        ],
        _ => vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit],
    };

    BlockingStartupError {
        origin: origin.into_blocking_origin(generation),
        stage: BlockingErrorStage::NetworkStartup,
        kind: BlockingStartupErrorKind::NetworkStartupFailed {
            operation,
            port,
            reason,
        },
        technical_message,
        recovery_actions,
    }
}

pub fn activation_timed_out(
    origin: ActivationOrigin,
    generation: u64,
    technical_message: String,
) -> BlockingStartupError {
    BlockingStartupError {
        origin: origin.into_blocking_origin(generation),
        stage: BlockingErrorStage::ActivationRuntime,
        kind: BlockingStartupErrorKind::ActivationTimedOut,
        technical_message,
        recovery_actions: vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit],
    }
}

fn runtime_permissions_missing(
    origin: BlockingErrorOrigin,
    missing: Vec<SetupPermissionKind>,
    technical_message: String,
) -> BlockingStartupError {
    BlockingStartupError {
        origin,
        stage: BlockingErrorStage::RuntimePermissionCheck,
        kind: BlockingStartupErrorKind::RequiredRuntimePermissionsMissing { missing },
        technical_message,
        recovery_actions: vec![
            StartupRecoveryAction::RequestPermission,
            StartupRecoveryAction::Retry,
            StartupRecoveryAction::OpenSystemSettings,
            StartupRecoveryAction::Exit,
        ],
    }
}

fn instance_coordination_error(kind: BlockingStartupErrorKind, technical_message: String) -> BlockingStartupError {
    BlockingStartupError {
        origin: BlockingErrorOrigin::SecondInstance,
        stage: BlockingErrorStage::InstanceCoordination,
        kind,
        technical_message,
        recovery_actions: vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit],
    }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::bootstrap::SetupPermissionKind;
    use lianyin_share::structs::lifecycle::{
        ActivationRuntimeFailureComponent, BlockingErrorOrigin, BlockingErrorStage, BlockingStartupErrorKind,
        NetworkStartupFailureReason, NetworkStartupOperation, SetupSubmitFailureReason, StartupRecoveryAction,
    };

    use super::{
        ActivationOrigin, activation_runtime_failed, control_socket_protocol_mismatch, existing_instance_unreachable,
        network_startup_failed, setup_submit_failed, storage_open_failed,
    };

    #[test]
    fn setup_submit_failed_sets_origin_stage_kind_and_actions() {
        let error = setup_submit_failed(
            SetupSubmitFailureReason::SetupStateWriteFailed,
            "setup state write failed".to_string(),
            42,
        );

        assert_eq!(error.origin, BlockingErrorOrigin::SetupActivation { generation: 42 });
        assert_eq!(error.stage, BlockingErrorStage::SetupSubmit);
        assert_eq!(
            error.kind,
            BlockingStartupErrorKind::SetupSubmitFailed {
                reason: SetupSubmitFailureReason::SetupStateWriteFailed,
            }
        );
        assert_eq!(
            error.recovery_actions,
            vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit]
        );
    }

    #[test]
    fn activation_origin_maps_setup_and_completed_differently() {
        let setup = activation_runtime_failed(
            ActivationOrigin::Setup,
            7,
            ActivationRuntimeFailureComponent::ActorStartup,
            "actor startup failed".to_string(),
        );
        let completed = activation_runtime_failed(
            ActivationOrigin::CompletedSetup,
            8,
            ActivationRuntimeFailureComponent::StateRestore,
            "state restore failed".to_string(),
        );

        assert_eq!(setup.origin, BlockingErrorOrigin::SetupActivation { generation: 7 });
        assert_eq!(
            completed.origin,
            BlockingErrorOrigin::CompletedSetupActivation { generation: 8 }
        );
    }

    #[test]
    fn network_port_failure_includes_edit_port_action() {
        let error = network_startup_failed(
            ActivationOrigin::CompletedSetup,
            9,
            NetworkStartupOperation::ResolvePort,
            Some(12121),
            NetworkStartupFailureReason::PortInUse {
                port: 12121,
                auto_exhausted: true,
            },
            "port in use".to_string(),
        );

        assert_eq!(error.stage, BlockingErrorStage::NetworkStartup);
        assert_eq!(
            error.kind,
            BlockingStartupErrorKind::NetworkStartupFailed {
                operation: NetworkStartupOperation::ResolvePort,
                port: Some(12121),
                reason: NetworkStartupFailureReason::PortInUse {
                    port: 12121,
                    auto_exhausted: true,
                },
            }
        );
        assert!(error.recovery_actions.contains(&StartupRecoveryAction::EditPort));
        assert!(error.recovery_actions.contains(&StartupRecoveryAction::Retry));
        assert!(error.recovery_actions.contains(&StartupRecoveryAction::Exit));
    }

    #[test]
    fn network_port_permission_denied_includes_edit_port_action() {
        let error = network_startup_failed(
            ActivationOrigin::CompletedSetup,
            10,
            NetworkStartupOperation::BuildEndpointServer,
            Some(12122),
            NetworkStartupFailureReason::PortPermissionDenied { port: 12122 },
            "port permission denied".to_string(),
        );

        assert!(error.recovery_actions.contains(&StartupRecoveryAction::EditPort));
        assert!(error.recovery_actions.contains(&StartupRecoveryAction::Retry));
        assert!(error.recovery_actions.contains(&StartupRecoveryAction::Exit));
    }

    #[test]
    fn storage_open_failed_sets_process_startup_storage_fields() {
        let error = storage_open_failed("sqlite open failed".to_string());

        assert_eq!(error.origin, BlockingErrorOrigin::ProcessStartup);
        assert_eq!(error.stage, BlockingErrorStage::StorageOpen);
        assert_eq!(error.kind, BlockingStartupErrorKind::StorageOpenFailed);
        assert_eq!(error.technical_message, "sqlite open failed");
        assert_eq!(
            error.recovery_actions,
            vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit]
        );
    }

    #[test]
    fn instance_coordination_errors_use_second_instance_origin() {
        let unreachable = existing_instance_unreachable("owner socket did not respond".to_string());
        assert_eq!(unreachable.origin, BlockingErrorOrigin::SecondInstance);
        assert_eq!(unreachable.stage, BlockingErrorStage::InstanceCoordination);
        assert_eq!(unreachable.kind, BlockingStartupErrorKind::ExistingInstanceUnreachable);
        assert_eq!(
            unreachable.recovery_actions,
            vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit]
        );

        let protocol = control_socket_protocol_mismatch("protocol mismatch".to_string());
        assert_eq!(protocol.origin, BlockingErrorOrigin::SecondInstance);
        assert_eq!(protocol.stage, BlockingErrorStage::InstanceCoordination);
        assert_eq!(protocol.kind, BlockingStartupErrorKind::ControlSocketProtocolMismatch);
    }

    #[test]
    fn required_runtime_permissions_missing_maps_activation_origins_and_sets_permission_fields() {
        let setup = super::required_runtime_permissions_missing(
            ActivationOrigin::Setup,
            11,
            vec![SetupPermissionKind::Storage],
            "storage permission denied".to_string(),
        );
        let completed = super::required_runtime_permissions_missing(
            ActivationOrigin::CompletedSetup,
            12,
            vec![SetupPermissionKind::LocalNetwork],
            "local network permission denied".to_string(),
        );

        assert_eq!(setup.origin, BlockingErrorOrigin::SetupActivation { generation: 11 });
        assert_ne!(setup.origin, BlockingErrorOrigin::ProcessStartup);
        assert_eq!(
            completed.origin,
            BlockingErrorOrigin::CompletedSetupActivation { generation: 12 }
        );
        assert_ne!(completed.origin, BlockingErrorOrigin::ProcessStartup);
        assert_eq!(setup.stage, BlockingErrorStage::RuntimePermissionCheck);
        assert_eq!(
            setup.kind,
            BlockingStartupErrorKind::RequiredRuntimePermissionsMissing {
                missing: vec![SetupPermissionKind::Storage],
            }
        );
        assert_eq!(
            setup.recovery_actions,
            vec![
                StartupRecoveryAction::RequestPermission,
                StartupRecoveryAction::Retry,
                StartupRecoveryAction::OpenSystemSettings,
                StartupRecoveryAction::Exit,
            ]
        );
    }
}
