//! Catalog operation diagnostics.
use super::{CatalogFailedWork, CatalogOperation};
use crate::{
    db::CatalogSourceChanged,
    endpoint_client::{RemoteRequestError, SharedReadRequestError},
};
use lianyin_share::structs::{external_source::ExternalSourceError, request::PlaybackSourceFailure};

/// Do not log arbitrary anyhow chains: adapters may include URLs or file names.
pub(crate) fn failure_reason(error: &anyhow::Error) -> String {
    for cause in error.chain() {
        if let Some(error) = cause.downcast_ref::<ExternalSourceError>() {
            return error.to_string();
        }
        if let Some(error) = cause.downcast_ref::<PlaybackSourceFailure>() {
            return error.to_string();
        }
        if let Some(error) = cause.downcast_ref::<std::io::Error>() {
            return format!("io:{:?}", error.kind());
        }
        if let Some(error) = cause.downcast_ref::<symphonia::core::errors::Error>() {
            use symphonia::core::errors::Error::*;
            return match error {
                IoError(error) => format!("io:{:?}", error.kind()),
                DecodeError(_) => "media:decode".into(),
                SeekError(_) => "media:seek".into(),
                Unsupported(_) => "media:unsupported".into(),
                LimitError(_) => "media:limit".into(),
                ResetRequired => "media:reset_required".into(),
            };
        }
        if let Some(error) = cause.downcast_ref::<SharedReadRequestError>() {
            return error.status_code().map_or_else(
                || format!("peer:{}", error.kind()),
                |status| format!("peer:http:{}", status.as_u16()),
            );
        }
        if let Some(error) = cause.downcast_ref::<RemoteRequestError>() {
            return match error {
                RemoteRequestError::PermissionDenied => "peer:permission_denied",
                RemoteRequestError::Transport(reason) => {
                    return reason.status_code().map_or_else(
                        || "peer:network".into(),
                        |status| format!("peer:http:{}", status.as_u16()),
                    );
                }
                RemoteRequestError::Parse(_) => "peer:invalid_response",
                RemoteRequestError::EpochRecoveryRequired(_) => "peer:epoch_changed",
            }
            .into();
        }
        if let Some(error) = cause.downcast_ref::<rusqlite::Error>() {
            return match error {
                rusqlite::Error::SqliteFailure(code, _) => format!("database:{:?}:{}", code.code, code.extended_code),
                _ => "database:operation_failed".into(),
            };
        }
        if cause.is::<CatalogSourceChanged>() {
            return "source_changed".into();
        }
        if cause.is::<tokio::task::JoinError>() {
            return "worker_join_failed".into();
        }
    }
    "unclassified".into()
}

/// Stable within logs without disclosing server URLs, media names or paths.
pub(crate) fn item_key(value: &str) -> String {
    blake3::hash(value.as_bytes()).to_hex()[..16].to_owned()
}

impl CatalogOperation {
    pub(crate) fn diagnostic_id(&self) -> String {
        self.id.clone()
    }

    /// Cancelled work is expected; settlement and delivery failures are not.
    pub(crate) fn report_work_failure(&self, stage: &'static str, item: Option<&str>, error: &anyhow::Error) {
        if self.cancelled.is_cancelled() {
            tracing::debug!(operation_id = %self.diagnostic_id(), stage, "Catalog work cancelled");
        } else {
            self.report_failure(stage, item, error);
        }
    }

    pub(crate) fn report_failure(&self, stage: &'static str, item: Option<&str>, error: &anyhow::Error) {
        let item_key = item.map(item_key);
        tracing::warn!(operation_id = %self.diagnostic_id(), stage, ?item_key,
            reason = %failure_reason(error), "Catalog work failed");
    }

    pub(crate) fn report_incomplete(&self, stage: &'static str, work: &CatalogFailedWork, count: usize) {
        if self.cancelled.is_cancelled() {
            return;
        }
        let (scope, item) = match work {
            CatalogFailedWork::ExternalPath { href, file } => {
                (if *file { "file" } else { "directory" }, Some(href.as_str()))
            }
            CatalogFailedWork::Children { library_id, .. } => ("children", Some(library_id.as_str())),
            CatalogFailedWork::Pages { library_id, .. } => ("page", Some(library_id.as_str())),
            CatalogFailedWork::Details { .. } => ("details", None),
            CatalogFailedWork::WholeTarget => ("whole_target", None),
        };
        let item_key = item.map(item_key);
        tracing::warn!(operation_id = %self.diagnostic_id(), stage, scope, ?item_key, count,
            "Catalog response incomplete");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_diagnostics_preserve_typed_reason_without_sensitive_context() {
        let error = anyhow::Error::new(ExternalSourceError::HttpStatus(503))
            .context("GET https://private.invalid/secret-track?token=credential");
        assert_eq!(failure_reason(&error), "external source returned HTTP 503");
        let error = anyhow::Error::new(std::io::Error::new(std::io::ErrorKind::TimedOut, "secret path"));
        assert_eq!(failure_reason(&error), "io:TimedOut");
        let error = anyhow::anyhow!("secret path and credentials");
        assert_eq!(failure_reason(&error), "unclassified");
    }
}
