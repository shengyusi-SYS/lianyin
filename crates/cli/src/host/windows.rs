use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::Path;
use tokio::process::Command;
use windows::{
    Win32::{
        Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HLOCAL, LocalFree, SetHandleInformation},
        UI::Shell::CommandLineToArgvW,
    },
    core::HSTRING,
};

pub(super) async fn desktop_launch(binary: std::path::PathBuf) -> Result<Option<super::Launch>> {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut session = 0;
    // SAFETY: the output points to a live u32 for the duration of the call.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }?;
    if session != 0 {
        return Ok(Some(super::Launch::Direct(binary)));
    }
    let Some(session) = active_desktop()? else {
        return Ok(None);
    };
    // TASK_LOGON_INTERACTIVE_TOKEN (3), TASK_CREATE (2), TASK_RUN_USE_SESSION_ID (4).
    // No password, scheduled trigger or persistent task is needed.
    let mut command = powershell(
        r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$scheduler = New-Object -ComObject Schedule.Service
$scheduler.Connect()
$folder = $scheduler.GetFolder('\')
$task = $scheduler.NewTask(0)
$task.Principal.UserId = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$task.Principal.LogonType = 3
$task.Settings.DisallowStartIfOnBatteries = $false
$task.Settings.StopIfGoingOnBatteries = $false
$task.Settings.ExecutionTimeLimit = 'PT0S'
$action = $task.Actions.Create(0)
$action.Path = $env:LIANYIN_DESKTOP_EXE
$action.WorkingDirectory = Split-Path -Parent $action.Path
$name = 'Lianyin-Start-' + [guid]::NewGuid()
$registered = $folder.RegisterTaskDefinition($name, $task, 2, $task.Principal.UserId, $null, 3)
try {
    $null = $registered.RunEx($null, 4, [int]$env:LIANYIN_DESKTOP_SESSION, $null)
} finally {
    $folder.DeleteTask($name, 0)
}
"#,
    );
    command
        .env("LIANYIN_DESKTOP_EXE", binary)
        .env("LIANYIN_DESKTOP_SESSION", session.to_string());
    Ok(Some(super::Launch::Session(command)))
}

fn active_desktop() -> Result<Option<u32>> {
    use windows::{
        Win32::{
            Security::Authentication::Identity::{GetUserNameExW, NameSamCompatible},
            System::RemoteDesktop::{WTSActive, WTSEnumerateSessionsExW, WTSFreeMemoryExW, WTSTypeSessionInfoLevel1},
        },
        core::PWSTR,
    };
    let mut account = [0u16; 512];
    let mut size = account.len() as u32;
    let mut sessions = std::ptr::null_mut();
    let mut count = 0;
    let mut level = 1;
    // SAFETY: the account buffer is sized in WCHARs. Read WTS-owned strings only
    // while the level-1 array is live, copying just the matching session id.
    unsafe {
        if !GetUserNameExW(NameSamCompatible, Some(PWSTR(account.as_mut_ptr())), &mut size) {
            return Err(windows::core::Error::from_thread()).context("identify Windows account");
        }
        let account = String::from_utf16(&account[..size as usize])?;
        WTSEnumerateSessionsExW(None, &mut level, 0, &mut sessions, &mut count)?;
        if sessions.is_null() {
            return Ok(None);
        }
        let desktop = std::slice::from_raw_parts(sessions, count as usize)
            .iter()
            .find_map(|s| {
                if s.State != WTSActive || s.SessionId == 0 || s.pUserName.is_null() || s.pDomainName.is_null() {
                    return None;
                }
                let name = format!("{}\\{}", s.pDomainName.to_string().ok()?, s.pUserName.to_string().ok()?);
                name.eq_ignore_ascii_case(&account).then_some(s.SessionId)
            });
        WTSFreeMemoryExW(WTSTypeSessionInfoLevel1, sessions.cast(), count)?;
        Ok(desktop)
    }
}

pub(super) fn detach_parent_stdio() -> Result<()> {
    use std::os::windows::io::AsRawHandle;

    // Command duplicates the explicitly configured child streams. Keep the
    // CLI's original handles out of that child so callers can observe EOF.
    for raw in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        let handle = HANDLE(raw);
        if handle.is_invalid() {
            continue;
        }
        // SAFETY: these are borrowed standard handles; change only inheritance,
        // without closing them or changing the CLI's own input/output.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }
            .context("detach CLI standard handles from background host")?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Registration {
    name: String,
    path_name: String,
}
pub(super) struct Service {
    name: String,
}

fn powershell(script: &str) -> Command {
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    command
}

impl Service {
    pub(super) async fn run(&self, action: &str) -> Result<()> {
        let script = if action == "restart" {
            "Restart-Service -Name $env:LIANYIN_TARGET_SERVICE -ErrorAction Stop"
        } else {
            "Start-Service -Name $env:LIANYIN_TARGET_SERVICE -ErrorAction Stop"
        };
        super::output(powershell(script).env("LIANYIN_TARGET_SERVICE", &self.name)).await?;
        Ok(())
    }
}

pub(crate) fn arguments(value: &str) -> Result<Vec<String>> {
    let mut count = 0;
    // SAFETY: Windows owns the returned contiguous allocation. Copy each
    // NUL-terminated argument before freeing it once with LocalFree.
    unsafe {
        let pointer = CommandLineToArgvW(&HSTRING::from(value), &mut count);
        if pointer.is_null() {
            return Err(windows::core::Error::from_thread()).context("decode Windows command line");
        }
        let result = std::slice::from_raw_parts(pointer, count as usize)
            .iter()
            .map(|argument| argument.to_string().context("decode Windows argument"))
            .collect();
        let _ = LocalFree(Some(HLOCAL(pointer.cast())));
        result
    }
}

pub(super) async fn find_service(profile: &Path) -> Result<Option<Service>> {
    let raw = super::output(&mut powershell(
        r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
$identity = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
$services = @(Get-CimInstance Win32_Service | Where-Object {
    $account = [string]$_.StartName
    if ($account.StartsWith('.\')) { $account = $env:COMPUTERNAME + $account.Substring(1) }
    $account -eq $identity -and $_.PathName -match 'lianyin-backend\.exe'
} | Select-Object Name,PathName)
ConvertTo-Json -InputObject $services -Compress
"#,
    ))
    .await?;
    let registrations: Vec<Registration> = serde_json::from_str(raw.trim()).context("read SCM registrations")?;
    let mut found = None;
    for service in registrations {
        let args = arguments(&service.path_name)?;
        let Some(executable) = args.first() else {
            continue;
        };
        if !Path::new(executable)
            .file_name()
            .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("lianyin-backend.exe"))
        {
            continue;
        }
        if !super::matches_profile(&args, profile)? {
            continue;
        }
        if found.is_some() {
            bail!("Multiple installed services use this profile / 多个已安装服务使用此目录");
        }
        found = Some(Service { name: service.name });
    }
    Ok(found)
}
