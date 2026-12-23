//! 应用初始化状态
//!
//! 独立于 identity.json，追踪用户首次引导流程的进度。
//! 只有彻底重置（清除数据/卸载）才会重新触发初始化引导。

use chrono::Utc;
use serde::{Deserialize, Serialize};

/// 初始化进度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SetupProgress {
    /// 需要完成初始化引导
    Required,
    /// 已完成
    Completed { completed_at: u64 },
}

/// 应用初始化状态，持久化到 `setup_state.json`。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetupState {
    /// 引导流程进度
    pub progress: SetupProgress,
    /// 本机辅助接受记录；损坏或旧格式缺失不撤销既有完成状态。
    #[serde(
        default,
        deserialize_with = "deserialize_license_acceptance",
        skip_serializing_if = "Option::is_none"
    )]
    pub license_acceptance: Option<LicenseAcceptance>,
}

/// 仅本机保存，不代表用户身份、商业授权或付费权益。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LicenseAcceptance {
    pub version: String,
    pub accepted_at: u64,
}

fn deserialize_license_acceptance<'de, D>(deserializer: D) -> Result<Option<LicenseAcceptance>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value::<LicenseAcceptance>(value)
        .ok()
        .filter(|record| !record.version.trim().is_empty()))
}

impl Default for SetupState {
    fn default() -> Self {
        Self {
            progress: SetupProgress::Required,
            license_acceptance: None,
        }
    }
}

impl SetupState {
    /// 是否已完成初始化引导。
    pub fn is_completed(&self) -> bool {
        matches!(self.progress, SetupProgress::Completed { .. })
    }

    /// 标记为已完成。
    pub fn mark_completed(&mut self) {
        self.progress = SetupProgress::Completed {
            completed_at: Utc::now().timestamp() as u64,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn license_acceptance_round_trip_preserves_version_and_time() {
        let input = json!({"progress":{"state":"completed","completed_at":42},
            "license_acceptance":{"version":"personal-use-2026-09-23","accepted_at":41}});
        let state: SetupState = serde_json::from_value(input.clone()).expect("valid persisted state");
        assert!(state.is_completed());
        assert_eq!(serde_json::to_value(state).expect("serialize"), input);
    }

    #[test]
    fn license_invalid_optional_record_does_not_revoke_legacy_completed_state() {
        for value in [
            serde_json::Value::Null,
            json!("broken"),
            json!({"version":12}),
            json!({"version":"","accepted_at":4}),
            json!({"version":"old","accepted_at":"bad"}),
        ] {
            let state: SetupState = serde_json::from_value(json!({
                "progress":{"state":"completed","completed_at":42},"license_acceptance":value
            }))
            .expect("optional corrupt record must not corrupt completion");
            assert!(state.is_completed());
            assert!(serde_json::to_value(state).expect("serialize")["license_acceptance"].is_null());
        }
        let state: SetupState =
            serde_json::from_str(r#"{"progress":{"state":"completed","completed_at":42}}"#).expect("legacy state");
        assert!(state.is_completed());
    }
}
