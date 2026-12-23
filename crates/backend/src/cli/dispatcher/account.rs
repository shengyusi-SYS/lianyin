use super::*;
use lianyin_share::structs::{
    commercial_authorization::{AssistedActivationFailure, CommercialAuthorizationMutationOutcome},
    invoke::{
        CancelAssistedActivationInvoke, CancelCommercialDeviceLoginInvoke, GetCommercialPageUrlInvoke,
        PollCommercialDeviceLoginInvoke, StartAssistedActivationInvoke,
    },
};

pub(super) async fn dispatch(client: &InvokeClient, command: CommercialCommand) -> Result<Value, CliError> {
    match command {
        CommercialCommand::Status => to_value(client.get_commercial_authorization().await.map_err(backend_error)?),
        CommercialCommand::Verify => to_value(client.refresh_commercial_authorization().await.map_err(backend_error)?),
        CommercialCommand::ActivateDevice => mutation(
            client.enable_commercial_current_device().await.map_err(backend_error)?,
            "activate",
        ),
        CommercialCommand::StartTrial => mutation(
            client.start_commercial_trial().await.map_err(backend_error)?,
            "start-trial",
        ),
        CommercialCommand::PageUrl { page } => Ok(
            json!({"url": client.get_commercial_page_url(GetCommercialPageUrlInvoke { page }).await.map_err(backend_error)?}),
        ),
        CommercialCommand::ActivationStart { endpoint_id } => {
            let operation_id = client
                .start_assisted_activation(StartAssistedActivationInvoke { endpoint_id })
                .await
                .map_err(backend_error)?
                .map_err(assisted_error)?;
            Ok(json!({"operation_id": operation_id}))
        }
        CommercialCommand::ActivationStatus => to_value(client.get_assisted_activation().await.map_err(backend_error)?),
        CommercialCommand::ActivationCancel { operation_id } => to_value(
            client
                .cancel_assisted_activation(CancelAssistedActivationInvoke {
                    operation_id: parse_uuid(&operation_id, "operation_id")?,
                })
                .await
                .map_err(backend_error)?
                .map_err(assisted_error)?,
        ),
        CommercialCommand::Logout => to_value(
            client
                .logout_commercial_platform_session()
                .await
                .map_err(backend_error)?,
        ),
        CommercialCommand::LoginStart => to_value(client.start_commercial_device_login().await.map_err(backend_error)?),
        CommercialCommand::LoginPoll { attempt_id } => to_value(
            client
                .poll_commercial_device_login(PollCommercialDeviceLoginInvoke { attempt_id })
                .await
                .map_err(backend_error)?,
        ),
        CommercialCommand::LoginCancel { attempt_id } => {
            client
                .cancel_commercial_device_login(CancelCommercialDeviceLoginInvoke { attempt_id })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "cancelled": true }))
        }
    }
}

fn mutation(outcome: CommercialAuthorizationMutationOutcome, action: &str) -> Result<Value, CliError> {
    match outcome {
        CommercialAuthorizationMutationOutcome::Complete { authorization } => to_value(authorization),
        CommercialAuthorizationMutationOutcome::ConflictRefreshed { .. } => {
            Err(backend_error(format!("账号状态已更新，请重新执行 account {action}")))
        }
    }
}

fn assisted_error(failure: AssistedActivationFailure) -> CliError {
    let code = if failure == AssistedActivationFailure::InvalidRequest {
        CliErrorCode::InvalidArgument
    } else {
        CliErrorCode::BackendError
    };
    CliError::new(code, format!("assisted activation: {failure}"))
}
