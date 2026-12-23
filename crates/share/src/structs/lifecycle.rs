//! 应用生命周期类型
//!
//! 定义启动/关闭/网络状态等跨前后端共享的生命周期类型。

use serde::{Deserialize, Serialize};

use super::bootstrap::SetupPermissionKind;

// ─── SetupPhase ───────────────────────────────────────────────

/// 初始化向导中的阶段（用于前端 UI 状态）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetupPhase {
    /// 就绪，等待用户操作
    Ready,
    /// 正在提交激活
    Activating,
    /// 激活失败
    ActivationError,
}

// ─── AppLifecycle ─────────────────────────────────────────────

/// 应用整体生命周期阶段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppLifecycle {
    /// 初始化向导宿主（setup 未完成或首次启动）
    SetupHost,
    /// 已激活，正常运行
    Activated,
    /// 正在关闭
    ShuttingDown,
}

// ─── BlockingStartupError ────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockingErrorOrigin {
    ProcessStartup,
    SecondInstance,
    SetupActivation { generation: u64 },
    CompletedSetupActivation { generation: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockingErrorStage {
    InstanceCoordination,
    StorageOpen,
    SetupSubmit,
    RuntimePermissionCheck,
    ActivationRuntime,
    NetworkStartup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkStartupOperation {
    ResolvePort,
    BuildEndpointServer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkStartupFailureReason {
    PortInUse { port: u16, auto_exhausted: bool },
    PortPermissionDenied { port: u16 },
    PortInvalidConfig,
    EndpointBuildFailed { message: String },
    Other { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetupSubmitFailureReason {
    SetupStateWriteFailed,
    BackendSettingsWriteFailed,
    Other { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActivationRuntimeFailureComponent {
    ActorStartup,
    DeviceManager,
    HandlerRuntime,
    StateRestore,
    Other { component: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockingStartupErrorKind {
    ExistingInstanceUnreachable,
    ExistingInstanceActivationFailed,
    InstanceLockUnavailable,
    InstanceLockIoFailed,
    ControlSocketUnavailable,
    ControlSocketProtocolMismatch,
    StorageOpenFailed,
    SetupSubmitFailed {
        reason: SetupSubmitFailureReason,
    },
    RequiredRuntimePermissionsMissing {
        missing: Vec<SetupPermissionKind>,
    },
    ActivationRuntimeFailed {
        component: ActivationRuntimeFailureComponent,
    },
    ActivationTimedOut,
    NetworkStartupFailed {
        operation: NetworkStartupOperation,
        port: Option<u16>,
        reason: NetworkStartupFailureReason,
    },
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartupRecoveryAction {
    RequestPermission,
    IgnoreLocalNetworkPermission,
    Retry,
    EditPort,
    OpenSystemSettings,
    Exit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockingStartupError {
    pub origin: BlockingErrorOrigin,
    pub stage: BlockingErrorStage,
    pub kind: BlockingStartupErrorKind,
    pub technical_message: String,
    pub recovery_actions: Vec<StartupRecoveryAction>,
}

// ─── NetworkStatus ────────────────────────────────────────────

/// 网络服务状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkStatus {
    /// 网络服务已禁用
    Disabled,
    /// 正常运行
    Running { port: u16 },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocking_startup_error_carries_network_startup_failure() {
        let error = BlockingStartupError {
            origin: BlockingErrorOrigin::CompletedSetupActivation { generation: 7 },
            stage: BlockingErrorStage::NetworkStartup,
            kind: BlockingStartupErrorKind::NetworkStartupFailed {
                operation: NetworkStartupOperation::ResolvePort,
                port: Some(12121),
                reason: NetworkStartupFailureReason::PortInUse {
                    port: 12121,
                    auto_exhausted: false,
                },
            },
            technical_message: "port 12121 is already in use".to_string(),
            recovery_actions: vec![
                StartupRecoveryAction::EditPort,
                StartupRecoveryAction::Retry,
                StartupRecoveryAction::Exit,
            ],
        };

        assert!(matches!(error.stage, BlockingErrorStage::NetworkStartup));
        assert_eq!(error.recovery_actions.len(), 3);
    }

    #[test]
    fn network_status_contract_only_has_disabled_and_running_serialization() {
        assert_eq!(
            serde_json::to_value(NetworkStatus::Disabled).expect("serialize disabled"),
            serde_json::json!("Disabled")
        );
        assert_eq!(
            serde_json::to_value(NetworkStatus::Running { port: 12121 }).expect("serialize running"),
            serde_json::json!({ "Running": { "port": 12121 } })
        );

        let degraded = serde_json::json!({
            "Degraded": {
                "reason": {
                    "PortInUse": {
                        "port": 12121,
                        "auto_exhausted": false
                    }
                }
            }
        });
        assert!(
            serde_json::from_value::<NetworkStatus>(degraded).is_err(),
            "NetworkStatus must reject removed Degraded contract"
        );
    }

    #[test]
    fn setup_submit_failure_reason_rejects_non_production_reasons() {
        assert!(
            serde_json::from_value::<SetupSubmitFailureReason>(serde_json::json!("CommandQueueFreezeFailed")).is_err(),
            "command queue freeze is an infallible state transition and must not be exposed as a submit failure"
        );
        assert!(
            serde_json::from_value::<SetupSubmitFailureReason>(serde_json::json!("StorageFlushFailed")).is_err(),
            "setup submit has no explicit storage flush operation and must not expose a dead failure reason"
        );
    }
}
