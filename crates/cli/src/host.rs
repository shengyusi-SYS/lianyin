//! Local process control. Business setup remains owned by Bootstrap.
use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use lianyin_local_ipc::contract::{CliCommand, CliError, CliErrorCode, CliResponse, ServiceCommand};
use tokio::{
    process::Command,
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;

use super::output;

#[cfg(target_os = "linux")]
#[path = "host/linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "host/macos.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "host/windows.rs"]
mod platform;

#[cfg(target_os = "windows")]
pub(super) use platform::arguments as windows_arguments;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Start,
    Gui,
    Headless,
    Restart,
}

impl Action {
    pub(super) fn from_command(command: &super::ServiceSubcommand) -> Option<Self> {
        use super::ServiceSubcommand::*;
        match command {
            Start { gui: true, .. } => Some(Self::Gui),
            Start { headless: true, .. } => Some(Self::Headless),
            Start { .. } => Some(Self::Start),
            Restart { .. } => Some(Self::Restart),
            _ => None,
        }
    }

    fn accepts(self, kind: Option<&str>) -> bool {
        match self {
            Self::Gui => kind == Some("gui"),
            Self::Headless => matches!(kind, Some("headless" | "container")),
            Self::Start | Self::Restart => true,
        }
    }
}

pub(super) async fn run(action: Action, ctx: &output::Context) -> CliResponse {
    match control(action).await {
        // An owner can acquire the lock before its IPC is ready, or win the
        // startup race. Check the actual host on every successful return path.
        Ok(response) if response.ok && !action.accepts(host_kind(&response)) => {
            other_host("Another host is running. Stop it before switching modes / 切换运行方式前请先停止当前宿主")
        }
        Ok(response) => response,
        Err(error) => {
            #[cfg(target_os = "macos")]
            if error.is::<ActionRequired>() {
                return other_host(&error.to_string());
            }
            CliResponse::failure(
                Uuid::now_v7().to_string(),
                CliError::new(
                    CliErrorCode::Unavailable,
                    format!(
                        "{}: {error:#}\n{}: {}",
                        ctx.locale.text("Could not start/restart host", "无法启动或重启宿主"),
                        ctx.locale
                            .text("After correcting the cause, retry", "修正上述原因后重试"),
                        ctx.command(
                            match action {
                                Action::Restart => &["service", "restart"][..],
                                Action::Start => &["service", "start"],
                                Action::Gui => &["service", "start", "--gui"],
                                Action::Headless => &["service", "start", "--headless"],
                            }
                            .iter()
                            .copied()
                        )
                    ),
                ),
            )
        }
    }
}

#[cfg(target_os = "macos")]
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct ActionRequired(String);

fn other_host(message: &str) -> CliResponse {
    CliResponse::failure(
        Uuid::now_v7().to_string(),
        CliError::new(CliErrorCode::Unavailable, message),
    )
}

async fn status() -> CliResponse {
    super::service_status(Uuid::now_v7().to_string()).await
}

pub(super) fn phase(response: &CliResponse) -> Option<&str> {
    response.data.as_ref()?.get("phase")?.as_str()
}

fn host_kind(response: &CliResponse) -> Option<&str> {
    response.data.as_ref()?.get("host_kind")?.as_str()
}

enum Launch {
    Direct(PathBuf),
    // The launcher exits after handing the process to the interactive desktop.
    Session(Command),
}

async fn control(action: Action) -> Result<CliResponse> {
    let restart = action == Action::Restart;
    // Reject deterministic address/path failures before observing a host.
    lianyin_local_ipc::platform_paths::cli_socket_path()?;
    let current = status().await;
    if !current.ok {
        // A recovered IPC connection is not evidence of a restart. Without
        // an identified owner, no restart has been submitted.
        if restart
            || current
                .error
                .as_ref()
                .is_some_and(|error| error.code != CliErrorCode::Unavailable)
        {
            return Ok(current);
        }
        // An owner may be initializing its IPC. Observe it; never spawn from a
        // transport failure alone. service_status verifies the real lock.
        return wait_for_state(false, None).await;
    }
    let stopped = phase(&current) == Some("stopped");
    let kind = host_kind(&current);
    if !restart && !stopped {
        return if phase(&current) == Some("starting") && action.accepts(kind) {
            wait_for_state(false, None).await
        } else {
            Ok(current)
        };
    }
    if std::env::var_os("LIANYIN_CONTAINER").is_some() || kind == Some("container") {
        return Ok(other_host(
            "Use the container platform to start or restart this container / 请通过容器平台启动或重启",
        ));
    }
    if !stopped && !matches!(kind, Some("gui" | "headless")) {
        return Ok(other_host("Unknown host. Restart it there / 请在当前宿主中重启"));
    }
    let profile = lianyin_share::data_dir();
    let exe = std::env::current_exe()?;
    // Resolve the replacement before requesting a graceful stop.
    let require_gui = action == Action::Gui || kind == Some("gui");
    let gui = if action == Action::Headless || kind == Some("headless") {
        None
    } else if let Some(binary) = gui_binary(&exe, &profile) {
        let launch = platform::desktop_launch(binary).await?;
        if launch.is_none() && require_gui {
            bail!("No interactive desktop for this account / 当前账户没有可用的图形桌面");
        }
        launch
    } else if require_gui {
        bail!("Desktop app unavailable for this profile / 当前数据目录没有可用的桌面版");
    } else {
        None
    };
    let desktop = gui.is_some();
    let launch = if let Some(launch) = gui {
        launch
    } else {
        if let Some(service) = platform::find_service(&profile).await? {
            service.run(if stopped { "start" } else { "restart" }).await?;
            let previous_pid = current.data.as_ref().and_then(|data| data["pid"].as_u64());
            return wait_for_state(false, previous_pid).await;
        }
        Launch::Direct(backend_binary(&exe).context("Standalone backend not found / 未找到独立后端")?)
    };
    if !stopped {
        let stopped =
            super::send_cli_command(Uuid::now_v7().to_string(), CliCommand::Service(ServiceCommand::Stop)).await;
        if !stopped.ok {
            return Ok(stopped);
        }
        let stopped = wait_stopped(stopped).await;
        if !stopped.ok {
            return Ok(stopped);
        }
    }
    match launch {
        Launch::Direct(binary) => spawn_host(binary, desktop).await,
        Launch::Session(mut command) => {
            output(&mut command).await.context("launch in desktop session")?;
            wait_for_state(false, None).await
        }
    }
}

/// IPC drains before the rest of the host. A released profile and a retired
/// owner together distinguish a completed shutdown from an accepted request.
pub(super) async fn wait_stopped(response: CliResponse) -> CliResponse {
    let pid = response.data.as_ref().and_then(|v| v["pid"].as_u64());
    match wait_for_state(true, pid).await {
        Ok(mut observed) => {
            observed.request_id = response.request_id;
            observed
        }
        Err(error) => CliResponse::failure(
            response.request_id,
            CliError::new(CliErrorCode::Unavailable, error.to_string()),
        ),
    }
}

fn still_running(pid: u64) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};
    let pid = Pid::from_u32(pid as u32);
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing());
    system
        .process(pid)
        .is_some_and(|p| !matches!(p.status(), ProcessStatus::Zombie | ProcessStatus::Dead))
}

async fn wait_for_state(stopped: bool, previous_pid: Option<u64>) -> Result<CliResponse> {
    tokio::select! {
        result = poll_state(stopped, previous_pid) => result,
        _ = tokio::signal::ctrl_c() => {
            let message = if stopped {
                "Stopped waiting; shutdown continues / 已结束等待，宿主继续退出"
            } else {
                "Stopped waiting; check service status / 已结束等待，请查询 service status"
            };
            Ok(CliResponse::failure(
                Uuid::now_v7().to_string(),
                CliError::new(CliErrorCode::Cancelled, message),
            ))
        }
    }
}

async fn poll_state(stopped: bool, previous_pid: Option<u64>) -> Result<CliResponse> {
    let end = Instant::now() + Duration::from_secs(45);
    loop {
        let current = status().await;
        let settled = if stopped {
            phase(&current) == Some("stopped") && !previous_pid.is_some_and(still_running)
        } else {
            matches!(phase(&current), Some("ready" | "setup_required" | "startup_failed"))
        };
        let same_process =
            previous_pid.is_some() && current.data.as_ref().and_then(|data| data["pid"].as_u64()) == previous_pid;
        if current.ok && settled && !same_process {
            return Ok(current);
        }
        if Instant::now() >= end {
            if !current.ok {
                return Ok(current);
            }
            bail!(
                "Host did not reach the requested state; check service status and this profile's log/ / 请查询 service status 和当前目录的 log/"
            );
        }
        sleep(Duration::from_millis(150)).await;
    }
}

fn gui_binary(exe: &Path, profile: &Path) -> Option<PathBuf> {
    // Desktop startup owns only the default data directory.
    if dunce::canonicalize(lianyin_share::resolve_data_dir(None)).ok()? != profile {
        return None;
    }
    #[cfg(target_os = "linux")]
    if let Some(image) = std::env::var_os("APPIMAGE").map(PathBuf::from)
        && exe.with_file_name("lianyin").is_file()
        && image.is_file()
    {
        return Some(image);
    }
    let sibling = exe.with_file_name(format!("lianyin{}", std::env::consts::EXE_SUFFIX));
    if sibling.is_file() {
        return Some(sibling);
    }
    #[cfg(windows)]
    {
        return std::env::split_paths(&std::env::var_os("PATH")?)
            .filter(|dir| dir.ends_with("cli") && dir.join("lianyinctl.cmd").is_file())
            .filter_map(|dir| Some(dir.parent()?.join("lianyin.exe")))
            .find(|path| path.is_file());
    }
    #[cfg(unix)]
    {
        let link = dirs::home_dir()?.join(".local/share/lianyin/gui/lianyinctl");
        let target = dunce::canonicalize(link).ok()?;
        #[cfg(target_os = "macos")]
        let target = target.with_file_name("lianyin");
        target.is_file().then_some(target)
    }
}

fn backend_binary(exe: &Path) -> Option<PathBuf> {
    let name = format!("lianyin-backend{}", std::env::consts::EXE_SUFFIX);
    let sibling = exe.with_file_name(&name);
    if sibling.is_file() {
        return Some(sibling);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&name))
        .find(|path| path.is_file())
}

async fn spawn_host(binary: PathBuf, desktop: bool) -> Result<CliResponse> {
    let profile = lianyin_share::data_dir();
    let logs = profile.join("log");
    std::fs::create_dir_all(&logs).context("prepare startup log")?;
    let log = if desktop {
        "gui-launch.log"
    } else {
        "headless-launch.log"
    };
    let output = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(logs.join(log))?;
    let mut command = Command::new(binary);
    if !desktop {
        command.arg("--data-dir").arg(&profile);
    }
    command
        .current_dir(&profile)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output);
    #[cfg(unix)]
    {
        // SAFETY: setsid is async-signal-safe, uses no captured Rust state and
        // detaches the child before exec. The original instance lock still owns exclusivity.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    #[cfg(windows)]
    {
        platform::detach_parent_stdio()?;
        command.creation_flags(0x08000000 | 0x00000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
    }
    let mut child = command.spawn().context("launch Lianyin host")?;
    tokio::select! {
        result = wait_for_state(false, None) => result,
        exit = child.wait() => bail!("Host exited ({}), see log/{log} / 宿主已退出，请查看启动日志", exit?),
    }
}

/// Invoke OS tools without a shell and retain their actual failure.
async fn output(command: &mut Command) -> Result<String> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    let output = timeout(Duration::from_secs(45), command.output())
        .await
        .context("service manager timed out")??;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    String::from_utf8(output.stdout).context("service manager returned invalid UTF-8")
}

fn matches_profile(arguments: &[String], profile: &Path) -> Result<bool> {
    let directory = arguments
        .windows(2)
        .find(|pair| pair[0] == "--data-dir")
        .map(|pair| pair[1].as_str())
        .or_else(|| arguments.iter().find_map(|arg| arg.strip_prefix("--data-dir=")));
    let directory = match directory {
        Some(path) => std::path::PathBuf::from(path),
        None => lianyin_share::resolve_data_dir(None),
    };
    // Installed services must use an absolute profile, as the deployment guides require.
    if !directory.is_absolute() {
        return Ok(false);
    }
    match dunce::canonicalize(&directory) {
        Ok(path) => Ok(path == profile),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("resolve registered service profile"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_host_registration_matches_exact_profile_with_spaces() {
        let temporary = tempfile::tempdir().unwrap();
        let music = temporary.path().join("music data");
        let other = temporary.path().join("other data");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let profile = dunce::canonicalize(&music).unwrap();
        let argv = vec![
            "/installed/lianyin-backend".to_owned(),
            "--data-dir".to_owned(),
            music.to_string_lossy().into_owned(),
        ];
        assert!(matches_profile(&argv, &profile).unwrap());
        assert!(!matches_profile(&argv, &dunce::canonicalize(other).unwrap()).unwrap());
        assert!(!matches_profile(&["--data-dir=relative".to_owned()], &profile).unwrap());
    }
}
