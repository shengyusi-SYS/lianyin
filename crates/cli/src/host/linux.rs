use std::{fs, path::Path};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tokio::process::Command;

pub(super) async fn desktop_launch(binary: std::path::PathBuf) -> Result<Option<super::Launch>> {
    if ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|s| !s.is_empty()))
    {
        return Ok(Some(super::Launch::Direct(binary)));
    }

    // SSH generally lacks display variables. Use the logged-in user's manager
    // and its environment, without guessing a display number or copying cookies.
    let Ok(environment) = super::output(Command::new("systemctl").args(["--user", "show-environment"])).await else {
        return Ok(None);
    };
    if !environment
        .lines()
        .any(|line| matches!(line.split_once('='), Some(("DISPLAY" | "WAYLAND_DISPLAY", value)) if !value.is_empty()))
    {
        return Ok(None);
    }
    let mut command = Command::new("systemd-run");
    command
        .args(["--user", "--quiet", "--collect", "--service-type=exec", "--"])
        .arg(binary);
    Ok(Some(super::Launch::Session(command)))
}

pub(super) struct Service {
    name: String,
    user: bool,
}

impl Service {
    pub(super) async fn run(&self, action: &str) -> Result<()> {
        manager_call(
            self.user,
            if action == "restart" {
                "RestartUnit"
            } else {
                "StartUnit"
            },
            &["ss", &self.name, "replace"],
        )
        .await?;
        Ok(())
    }
}

fn bus(user: bool) -> Command {
    let mut command = Command::new("busctl");
    if user {
        command.arg("--user");
    }
    command.arg("--json=short");
    command
}

async fn manager_call(user: bool, method: &str, arguments: &[&str]) -> Result<Value> {
    let raw = super::output(
        bus(user)
            .args([
                "call",
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
                method,
            ])
            .args(arguments),
    )
    .await?;
    let value: Value = serde_json::from_str(&raw).context("decode systemd response")?;
    Ok(value["data"].clone())
}

async fn property(user: bool, path: &str, name: &str) -> Result<Value> {
    let raw = super::output(bus(user).args([
        "get-property",
        "org.freedesktop.systemd1",
        path,
        "org.freedesktop.systemd1.Service",
        name,
    ]))
    .await?;
    let value: Value = serde_json::from_str(&raw).context("decode systemd property")?;
    Ok(value["data"].clone())
}

pub(super) async fn find_service(profile: &Path) -> Result<Option<Service>> {
    let mut found = None;
    let account = super::output(Command::new("id").arg("-un")).await?;
    // SAFETY: getuid only reads the calling process identity.
    let uid = unsafe { libc::getuid() };
    for user in [true, false] {
        let socket = if user {
            format!("/run/user/{uid}/bus")
        } else {
            "/run/dbus/system_bus_socket".into()
        };
        if !Path::new(&socket).exists() || !Path::new("/run/systemd/system").exists() {
            continue;
        }
        let listed = manager_call(user, "ListUnitFiles", &[]).await?;
        let entries = listed[0].as_array().context("systemd unit files missing")?;
        for entry in entries {
            let Some(path) = entry[0].as_str().map(Path::new) else {
                continue;
            };
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !name.ends_with(".service") || name.ends_with("@.service") {
                continue;
            }
            let contents = match fs::read_to_string(path) {
                Ok(contents) => contents,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).context("read installed service"),
            };
            // Only a discovery filter. The manager's resolved argv/account
            // below is authoritative, including overrides of this unit.
            if !contents.contains("lianyin-backend") {
                continue;
            }
            let object = manager_call(user, "LoadUnit", &["s", name]).await?;
            let object = object[0].as_str().context("systemd unit object path missing")?;
            let owner = property(user, object, "User").await?;
            let owner = owner.as_str().unwrap_or("");
            if !user && !(owner == account.trim() || owner == uid.to_string() || (owner.is_empty() && uid == 0)) {
                continue;
            }
            let commands = property(user, object, "ExecStart").await?;
            let commands = commands.as_array().context("systemd ExecStart missing")?;
            for command in commands {
                let executable = command[0].as_str().unwrap_or("");
                if Path::new(executable)
                    .file_name()
                    .is_none_or(|name| name != "lianyin-backend")
                {
                    continue;
                }
                let arguments: Vec<String> =
                    serde_json::from_value(command[1].clone()).context("systemd argv missing")?;
                if !super::matches_profile(&arguments, profile)? {
                    continue;
                }
                if found.is_some() {
                    bail!("Multiple installed services use this profile / 多个已安装服务使用此目录");
                }
                found = Some(Service {
                    name: name.into(),
                    user,
                });
            }
        }
    }
    Ok(found)
}
