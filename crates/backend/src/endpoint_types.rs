// Result types used by both peer callers and the shared player and library.
use lianyin_share::structs::request::DeviceSessionRejected;

/// 远端设备控制错误类型
///
/// 让 RemoteDeviceProxy 可以根据错误类型决定是否上报 DeviceManager。
#[derive(Debug, thiserror::Error)]
pub enum DeviceControlError {
    /// 远端 session 已失效（404 Not Found）
    #[error("session invalid: {0}")]
    SessionInvalid(String),
    /// 远端运行时暂不可用（无响应体的 503 Service Unavailable）
    #[error("runtime unavailable: {0}")]
    RuntimeUnavailable(String),
    /// 远端 owner epoch 已变化，需要进入现有恢复链
    #[error("epoch recovery required: owner_epoch={0}")]
    EpochRecoveryRequired(u64),
    /// 非空 503 响应体无法解析为 epoch recovery 响应
    #[error("response parse error: {0}")]
    Parse(String),
    /// 权限不足（403 Forbidden）
    #[error("forbidden: {0}")]
    Forbidden(String),
    /// 其他非成功 HTTP 状态码
    #[error("HTTP {0}: {1}")]
    OtherStatus(http::StatusCode, String),
    /// 传输层错误（连接失败、序列化失败等）
    #[error("transport error: {0}")]
    Transport(#[from] anyhow::Error),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DeviceSessionRequestError {
    #[error("remote device session rejected: action={:?}, reason={:?}, current_share_revision={:?}", .0.action, .0.reason, .0.current_share_revision)]
    Rejected(DeviceSessionRejected),
    #[error("remote device session protocol response is retryable (HTTP {status}, {category})")]
    RetryableProtocol {
        status: http::StatusCode,
        category: &'static str,
    },
    #[error("remote device session transport failure is retryable")]
    RetryableTransport,
}

impl DeviceSessionRequestError {
    pub fn rejects_zone_target(&self) -> bool {
        matches!(
            self,
            Self::RetryableProtocol {
                status: http::StatusCode::UNPROCESSABLE_ENTITY,
                category: "malformed_body",
            }
        )
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DeviceSessionReleaseError {
    #[error("remote device session release transport failure is retryable")]
    RetryableTransport,
    #[error("remote device session release protocol failure is retryable (HTTP {status})")]
    RetryableProtocol { status: http::StatusCode },
    #[error("remote device session release rejected terminally (HTTP {status})")]
    TerminalStatus { status: http::StatusCode },
}

impl DeviceControlError {
    /// 是否为 session 失效类错误
    pub fn is_session_invalid(&self) -> bool {
        matches!(self, Self::SessionInvalid(_))
    }
}

pub(crate) enum CoverResponse {
    Image { hash: Option<String>, bytes: Vec<u8> },
    Missing { confirmed: bool },
}

/// 远端请求的分类错误类型
///
/// 用于区分"权限不足"（403）、"传输/连接失败"和"JSON 解析失败"三类错误，
/// 让调用方可以根据错误类型决定后续行为（如 403 不重试）。
#[derive(Debug, thiserror::Error)]
pub enum RemoteRequestError {
    /// 远端返回 403 Forbidden（缺少所需权限）
    #[error("permission denied (403)")]
    PermissionDenied,
    /// 网络/连接/非 2xx 状态码错误
    #[error("transport error: {0}")]
    Transport(RemoteTransportReason),
    /// 响应体 JSON 解析失败
    #[error("parse error: {0}")]
    Parse(String),
    #[error("epoch recovery required: owner_epoch={0}")]
    EpochRecoveryRequired(u64),
}

/// `RemoteRequestError::Transport` 的可读载荷。
///
/// 外层业务分类保持兼容；具体网络失败与 HTTP 状态的区分只由 backend
/// crate 内的构造和 reachability 逻辑消费。
#[derive(Debug)]
pub struct RemoteTransportReason(RemoteTransportReasonKind);

#[derive(Debug)]
enum RemoteTransportReasonKind {
    Network(String),
    HttpStatus { status: http::StatusCode, context: String },
}

impl RemoteTransportReason {
    fn network(context: impl Into<String>) -> Self {
        Self(RemoteTransportReasonKind::Network(context.into()))
    }

    fn http_status(status: http::StatusCode, context: impl Into<String>) -> Self {
        Self(RemoteTransportReasonKind::HttpStatus {
            status,
            context: context.into(),
        })
    }

    pub(crate) fn status_code(&self) -> Option<http::StatusCode> {
        match self.0 {
            RemoteTransportReasonKind::Network(_) => None,
            RemoteTransportReasonKind::HttpStatus { status, .. } => Some(status),
        }
    }
}

impl std::fmt::Display for RemoteTransportReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            RemoteTransportReasonKind::Network(context) => formatter.write_str(context),
            RemoteTransportReasonKind::HttpStatus { status, context } => {
                write!(formatter, "{context} returned HTTP {status}")
            }
        }
    }
}

impl std::error::Error for RemoteTransportReason {}

impl RemoteRequestError {
    pub(crate) fn network_transport(context: impl Into<String>) -> Self {
        Self::Transport(RemoteTransportReason::network(context))
    }

    pub(crate) fn http_status_transport(status: http::StatusCode, context: impl Into<String>) -> Self {
        Self::Transport(RemoteTransportReason::http_status(status, context))
    }

    #[cfg(test)]
    pub(crate) fn transport_status_code(&self) -> Option<http::StatusCode> {
        match self {
            Self::Transport(reason) => reason.status_code(),
            Self::PermissionDenied | Self::Parse(_) | Self::EpochRecoveryRequired(_) => None,
        }
    }
}

/// Failure at the shared catalogue read boundary.
///
/// This stays below the public DTO boundary so the request owner can distinguish
/// permissions, HTTP responses and transport failures without parsing strings.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SharedReadRequestError {
    #[error("shared catalogue peer qualification is being revalidated")]
    Revalidating,
    #[error("shared read terminal HTTP {status}: {body}")]
    TerminalStatus { status: http::StatusCode, body: String },
    #[error("shared read retryable HTTP {status}: {body}")]
    RetryableStatus { status: http::StatusCode, body: String },
    #[error("shared read transport error: {0}")]
    Transport(#[source] anyhow::Error),
    #[error("shared read response body timed out")]
    BodyTimeout,
    #[error("shared read parse error: {0}")]
    Parse(#[source] anyhow::Error),
}

impl SharedReadRequestError {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Revalidating => "revalidating",
            Self::TerminalStatus { .. } | Self::RetryableStatus { .. } => "http_status",
            Self::Transport(_) => "transport",
            Self::BodyTimeout => "body_timeout",
            Self::Parse(_) => "invalid_json",
        }
    }

    pub(crate) fn status_code(&self) -> Option<http::StatusCode> {
        match self {
            Self::TerminalStatus { status, .. } | Self::RetryableStatus { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub(crate) fn access_denied(&self) -> bool {
        matches!(
            self.status_code(),
            Some(http::StatusCode::UNAUTHORIZED | http::StatusCode::FORBIDDEN)
        )
    }
}
