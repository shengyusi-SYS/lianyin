//! Native SCM boundary for the Headless executable. The existing process
//! function owns logging, storage, CLI draining and runtime cleanup.

use std::{ffi::c_void, sync::OnceLock};

use anyhow::{Context, Result, anyhow};
use clap::Parser;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use windows::{
    Win32::{
        Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_CANNOT_ACCEPT_CTRL, ERROR_SERVICE_SPECIFIC_ERROR},
        System::Services::{
            RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_PRESHUTDOWN, SERVICE_ACCEPT_STOP,
            SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_PRESHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING,
            SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED,
            SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
        },
    },
    core::{HSTRING, PWSTR},
};

use super::{HeadlessArgs, run_process};

#[path = "windows_headless_service/configuration.rs"]
mod configuration;
pub(super) use configuration::configure;

const STOP_TIMEOUT_MILLIS: u32 = 40_000;

struct ServiceControlContext {
    // SCM status handles are opaque and thread-safe. Store the handle value,
    // never dereference it; it remains valid until Stopped is reported.
    status_handle: usize,
    stop: UnboundedSender<Result<()>>,
}

// One SCM service per process. Keep callback context for the entire process,
// including failed status updates and controls already queued during stop.
static CONTROL: OnceLock<ServiceControlContext> = OnceLock::new();

pub(super) fn dispatch(name: &str) -> Result<()> {
    let mut name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: the null-terminated name and table live until the blocking
    // dispatcher returns. The callback uses the required system ABI.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }.context("Cannot enter Windows service dispatcher")
}

unsafe extern "system" fn service_main(_argument_count: u32, _arguments: *mut PWSTR) {
    if let Err(error) = run_service() {
        // Registration can fail before the process logger exists; normal host
        // failures are logged and flushed by run_process before SCM Stopped.
        eprintln!("Windows Headless service failed: {error:#}");
    }
}

fn run_service() -> Result<()> {
    // SCM callback arguments are transient start parameters. The registered
    // executable arguments own the persistent service name and profile path.
    let args = HeadlessArgs::try_parse()?;
    let name = args
        .windows_service
        .as_deref()
        .ok_or_else(|| anyhow!("Windows service entry requires --windows-service"))?;
    let (stop, mut stop_rx) = unbounded_channel();
    // SAFETY: the callback has the required ABI and uses only static context;
    // no caller-owned pointer or callback argument is dereferenced.
    let status = unsafe { RegisterServiceCtrlHandlerExW(&HSTRING::from(name), Some(service_control), None) }
        .context("Cannot register Windows service control handler")?;
    CONTROL
        .set(ServiceControlContext {
            status_handle: status.0 as usize,
            stop,
        })
        .map_err(|_| anyhow!("Windows service context was already initialized"))?;

    // Running means SCM controls can be received, not that business setup or
    // activation is complete. Business readiness remains service status IPC.
    let result = report_status(status, SERVICE_RUNNING, false).and_then(|()| {
        run_process(args, async move {
            stop_rx
                .recv()
                .await
                .ok_or_else(|| anyhow!("Windows service control channel closed"))?
        })
    });
    let stopped = report_status(status, SERVICE_STOPPED, result.is_err());
    result.and(stopped)
}

unsafe extern "system" fn service_control(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_PRESHUTDOWN => {
            let Some(context) = CONTROL.get() else {
                return ERROR_SERVICE_CANNOT_ACCEPT_CTRL.0;
            };
            // Publish the pending state before returning control to SCM.
            // Even an OS reporting failure must still start normal cleanup;
            // preserve its error for run_process and the final service status.
            let result = report_status(
                SERVICE_STATUS_HANDLE(context.status_handle as *mut c_void),
                SERVICE_STOP_PENDING,
                false,
            );
            let reply = if result.is_ok() {
                0
            } else {
                ERROR_SERVICE_CANNOT_ACCEPT_CTRL.0
            };
            let _ = context.stop.send(result);
            reply
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}

fn report_status(handle: SERVICE_STATUS_HANDLE, state: SERVICE_STATUS_CURRENT_STATE, failed: bool) -> Result<()> {
    let stopping = state == SERVICE_STOP_PENDING;
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_PRESHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: if failed { ERROR_SERVICE_SPECIFIC_ERROR.0 } else { 0 },
        dwServiceSpecificExitCode: u32::from(failed),
        dwCheckPoint: u32::from(stopping),
        dwWaitHint: if stopping { STOP_TIMEOUT_MILLIS } else { 0 },
    };
    // SAFETY: the handle comes from this process's SCM registration and the
    // fully initialized status is borrowed only for this synchronous call.
    unsafe { SetServiceStatus(handle, &status) }.context("Cannot report Windows service status")
}
