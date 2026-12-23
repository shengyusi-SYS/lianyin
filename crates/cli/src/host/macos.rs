use anyhow::{Context, Result, bail};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tokio::process::Command;

pub(super) async fn desktop_launch(binary: PathBuf) -> Result<Option<super::Launch>> {
    // SAFETY: getuid only reads the calling process identity.
    let uid = unsafe { libc::getuid() };
    if !Command::new("/bin/launchctl")
        .args(["print", &format!("gui/{uid}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await?
        .success()
    {
        return Ok(None);
    }
    if binary.ends_with("Contents/MacOS/lianyin") && std::env::var_os("SSH_CONNECTION").is_some() {
        let bundle = binary.ancestors().nth(3).context("resolve desktop bundle")?;
        let mut command = Command::new("/usr/bin/open");
        command.arg("-n").arg(bundle);
        return Ok(Some(super::Launch::Session(command)));
    }
    Ok(Some(super::Launch::Direct(binary)))
}

pub(super) struct Service {
    target: String,
    definition: PathBuf,
}
impl Service {
    pub(super) async fn run(&self, action: &str) -> Result<()> {
        // A normal service account can use IPC but cannot control system
        // launchd jobs. Do not stop a healthy daemon before discovering this.
        // SAFETY: geteuid only reads the calling process identity.
        if self.target.starts_with("system/") && unsafe { libc::geteuid() } != 0 {
            let shell = super::super::output::Context {
                program: Some("sudo".into()),
                ..Default::default()
            };
            let commands = if action == "restart" {
                format!(
                    "{}\n{}",
                    shell.command(["launchctl", "bootout", &self.target]),
                    shell.command(["launchctl", "bootstrap", "system", &self.definition.to_string_lossy()])
                )
            } else {
                shell.command(["launchctl", "kickstart", &self.target])
            };
            return Err(super::ActionRequired(format!(
                "System service control needs administrator rights; run / 系统服务控制需要管理员权限，请执行：\n{commands}"
            )).into());
        }
        let mut command = Command::new("launchctl");
        command.arg("kickstart");
        if action == "restart" {
            let response = super::super::send_cli_command(
                uuid::Uuid::now_v7().to_string(),
                lianyin_local_ipc::contract::CliCommand::Service(lianyin_local_ipc::contract::ServiceCommand::Stop),
            )
            .await;
            if !response.ok {
                bail!("Could not stop launchd host: {:?}", response.error);
            }
            let stopped = super::wait_stopped(response).await;
            if !stopped.ok {
                bail!("Could not confirm launchd host exit: {:?}", stopped.error);
            }
        }
        super::output(command.arg(&self.target)).await?;
        Ok(())
    }
}

pub(super) async fn find_service(profile: &Path) -> Result<Option<Service>> {
    // SAFETY: getuid only reads the calling process identity.
    let uid = unsafe { libc::getuid() };
    let account = super::output(Command::new("id").arg("-un")).await?;
    let mut roots = vec![("/Library/LaunchDaemons".into(), "system".to_owned())];
    if let Some(home) = dirs::home_dir() {
        roots.push((home.join("Library/LaunchAgents"), format!("gui/{uid}")));
    }
    roots.push(("/Library/LaunchAgents".into(), format!("gui/{uid}")));
    let mut found = None;
    for (root, domain) in roots {
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("read installed launchd services"),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "plist") {
                continue;
            }
            let value = plist::Value::from_file(&path).context("read launchd service")?;
            let Some(config) = value.as_dictionary() else {
                continue;
            };
            let Some(arguments) = config.get("ProgramArguments").and_then(plist::Value::as_array) else {
                continue;
            };
            let arguments: Vec<String> = arguments
                .iter()
                .filter_map(plist::Value::as_string)
                .map(str::to_owned)
                .collect();
            let Some(executable) = arguments.first() else {
                continue;
            };
            if Path::new(executable)
                .file_name()
                .is_none_or(|name| name != "lianyin-backend")
            {
                continue;
            }
            if domain == "system" {
                let owner = config
                    .get("UserName")
                    .and_then(plist::Value::as_string)
                    .unwrap_or("root");
                if owner != account.trim() {
                    continue;
                }
            }
            if !super::matches_profile(&arguments, profile)? {
                continue;
            }
            let label = config
                .get("Label")
                .and_then(plist::Value::as_string)
                .context("launchd service label missing")?;
            if found.is_some() {
                bail!("Multiple installed services use this profile / 多个已安装服务使用此目录");
            }
            found = Some(Service {
                target: format!("{domain}/{label}"),
                definition: path.clone(),
            });
        }
    }
    Ok(found)
}
