//! A failed connection alone cannot establish that a profile is stopped.
use super::{
    contract::{CLI_SCHEMA_VERSION, CliCommand, CliError, CliErrorCode, CliRequest, CliResponse, ServiceCommand},
    platform_paths,
    transport::{CLI_REQUEST_TIMEOUT, CliTransportError, send_request},
};
use serde_json::json;

pub async fn send_cli_command(request_id: String, command: CliCommand) -> CliResponse {
    let socket_path = match platform_paths::cli_socket_path() {
        Ok(path) => path,
        Err(error) => {
            return CliResponse::failure(request_id, CliError::new(CliErrorCode::Unavailable, error.to_string()));
        }
    };
    let mutation = command.is_mutation();
    let request = CliRequest {
        schema_version: CLI_SCHEMA_VERSION,
        profile_hash: platform_paths::profile_hash(),
        request_id: request_id.clone(),
        command,
    };
    match send_request(&socket_path, &request, CLI_REQUEST_TIMEOUT).await {
        Ok(response) => response,
        Err(error) => transport_failure(request_id, mutation, error),
    }
}

pub async fn service_status(request_id: String) -> CliResponse {
    let socket_path = match platform_paths::cli_socket_path() {
        Ok(path) => path,
        Err(error) => {
            return CliResponse::failure(request_id, CliError::new(CliErrorCode::Unavailable, error.to_string()));
        }
    };
    service_status_at(request_id, &socket_path, &platform_paths::lock_file_path()).await
}

pub async fn service_status_at(
    request_id: String,
    socket_path: &std::path::Path,
    lock_path: &std::path::Path,
) -> CliResponse {
    let request = CliRequest {
        schema_version: CLI_SCHEMA_VERSION,
        profile_hash: platform_paths::profile_hash(),
        request_id: request_id.clone(),
        command: CliCommand::Service(ServiceCommand::Status),
    };
    match send_request(socket_path, &request, CLI_REQUEST_TIMEOUT).await {
        Ok(response) => response,
        Err(CliTransportError::Unavailable(error)) => {
            // A failed connection alone does not prove the instance is stopped:
            // an older GUI host or a starting owner can still hold its lock.
            let lock_path = lock_path.to_path_buf();
            let stopped = tokio::task::spawn_blocking(move || -> Result<bool, String> {
                if !lock_path.try_exists().map_err(|error| error.to_string())? {
                    return Ok(true);
                }
                // Probe with the same non-blocking file lock as the desktop owner.
                fslock_guard::LockFileGuard::try_lock(&lock_path)
                    .map(|guard| guard.is_some())
                    .map_err(|error| error.to_string())
            })
            .await;
            match stopped {
                Ok(Ok(true)) => CliResponse::success(
                    request_id,
                    json!({
                        "running": false, "ready": false, "phase": "stopped",
                        "next_action": "Run `lianyinctl service start`.",
                    }),
                ),
                Ok(Ok(false)) => CliResponse::failure(
                    request_id,
                    CliError::new(
                        CliErrorCode::Unavailable,
                        format!(
                            "An instance holds this profile but its CLI is unavailable: {error:#}. Check the host logs and CLI version."
                        ),
                    ),
                ),
                Ok(Err(message)) => CliResponse::failure(request_id, CliError::new(CliErrorCode::Unavailable, message)),
                Err(error) => CliResponse::failure(
                    request_id,
                    CliError::new(CliErrorCode::Internal, format!("instance status check failed: {error}")),
                ),
            }
        }
        Err(error) => transport_failure(request_id, false, error),
    }
}

pub fn transport_failure(request_id: String, mutation: bool, error: CliTransportError) -> CliResponse {
    let code = match (&error, mutation) {
        (CliTransportError::Submitted(_), true) => CliErrorCode::Indeterminate,
        (CliTransportError::Internal(_), _) => CliErrorCode::Internal,
        _ => CliErrorCode::Unavailable,
    };
    CliResponse::failure(request_id, CliError::new(code, error.to_string()))
}
