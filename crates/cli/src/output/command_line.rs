use std::path::PathBuf;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use lianyin_local_ipc::contract::{AccessCommand, LibraryListScope, NodeCommand};
use lianyin_share::structs::catalog_metadata::CatalogUpdateTarget;

use super::*;

/// Presentation context shared by every suggested command.
#[derive(Clone, Default)]
pub(crate) struct Context {
    pub(crate) program: Option<String>,
    pub(crate) data_dir: Option<PathBuf>,
    pub(crate) details: bool,
    pub(crate) locale: crate::preferences::Locale,
    pub(crate) region_names: std::collections::HashMap<String, String>,
    pub(crate) output_names: std::collections::HashMap<String, String>,
    pub(crate) member_names: std::collections::HashMap<String, String>,
}

impl Context {
    pub(crate) fn command(&self, args: impl IntoIterator<Item = impl AsRef<str>>) -> String {
        self.command_for_shell(args, shell())
    }

    fn command_for_shell(&self, args: impl IntoIterator<Item = impl AsRef<str>>, shell: Shell) -> String {
        let program = self.program.as_deref().unwrap_or("lianyinctl");
        #[cfg(any(windows, test))]
        let program = if shell == Shell::Cmd {
            quoting::cmd_program(program)
        } else {
            quote(program, shell)
        };
        #[cfg(not(any(windows, test)))]
        let program = quote(program, shell);
        let mut words = vec![program];
        // PowerShell uses the call operator for quoted executable paths.
        #[cfg(any(windows, test))]
        if shell == Shell::PowerShell {
            words.insert(0, "&".into());
        }
        if let Some(path) = &self.data_dir {
            words.extend(["--data-dir".into(), quote(&path.to_string_lossy(), shell)]);
        }
        words.extend(args.into_iter().map(|arg| quote(arg.as_ref(), shell)));
        words.join(" ")
    }

    pub(super) fn hint(&self, lines: &mut Vec<String>, label: &str, args: impl IntoIterator<Item = impl AsRef<str>>) {
        lines.push(format!("{label}: {}", self.command(args)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_ux_windows_hint_matches_command_interpreter() {
        let ctx = Context {
            program: Some(r"C:\Program Files\Lianyin\lianyinctl.exe".into()),
            ..Default::default()
        };
        let words = ["zone", "remove-output", "Living room", "wasapi:{a}.{b}"];
        let cmd = ctx.command_for_shell(words, Shell::Cmd);
        assert_eq!(
            cmd,
            r#""C:\Program Files\Lianyin\lianyinctl.exe" zone remove-output ^"Living room^" ^"wasapi:{a}.{b}^""#
        );
        assert_eq!(quoting::cmd("A%UX%B"), "^\"A^%UX^%B^\"");
        assert_eq!(quoting::cmd("a\"&b"), "^\"a\\^\"^&b^\"");
        let powershell = ctx.command_for_shell(words, Shell::PowerShell);
        assert!(
            powershell.starts_with("& 'C:\\Program Files\\Lianyin\\lianyinctl.exe'"),
            "{powershell}"
        );
        assert!(powershell.ends_with("'Living room' 'wasapi:{a}.{b}'"), "{powershell}");
    }
}

#[path = "quoting.rs"]
mod quoting;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shell {
    #[cfg(any(not(windows), test))]
    Posix,
    #[cfg(any(windows, test))]
    PowerShell,
    #[cfg(any(windows, test))]
    Cmd,
}

fn quote(value: &str, shell: Shell) -> String {
    match shell {
        #[cfg(any(not(windows), test))]
        Shell::Posix => quoting::posix(value),
        #[cfg(any(windows, test))]
        Shell::PowerShell => quoting::powershell(value),
        #[cfg(any(windows, test))]
        Shell::Cmd => quoting::cmd(value),
    }
}

#[cfg(not(windows))]
fn shell() -> Shell {
    Shell::Posix
}

#[cfg(windows)]
fn shell() -> Shell {
    static SHELL: std::sync::OnceLock<Shell> = std::sync::OnceLock::new();
    *SHELL.get_or_init(|| {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, get_current_pid};
        let Some(pid) = get_current_pid().ok() else {
            return Shell::PowerShell;
        };
        let mut system = System::new();
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, ProcessRefreshKind::nothing());
        let Some(parent) = system.process(pid).and_then(|process| process.parent()) else {
            return Shell::PowerShell;
        };
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[parent]), false, ProcessRefreshKind::nothing());
        match system
            .process(parent)
            .map(|process| process.name().to_string_lossy().to_ascii_lowercase())
        {
            Some(name) if name == "cmd.exe" => Shell::Cmd,
            _ => Shell::PowerShell,
        }
    })
}

pub(super) fn target_words(target: &CatalogUpdateTarget) -> Result<[&str; 2]> {
    match target {
        CatalogUpdateTarget::Library(id) => Ok(["--library-id", id]),
        CatalogUpdateTarget::Musiclist(id) => Ok(["--musiclist-id", id]),
        CatalogUpdateTarget::ZoneExact { .. } => Err(anyhow!("Open Zone details to review exact metadata")),
    }
}

pub(super) fn page_footer(lines: &mut Vec<String>, data: &Value, command: &CliCommand, ctx: &Context) -> Result<()> {
    match required(data, "/has_more")?.as_bool() {
        Some(false) => return Ok(()),
        Some(true) => {}
        None => return Err(anyhow!("expected boolean has_more")),
    }
    let (mut words, limit): (Vec<String>, u32) = match command {
        CliCommand::Music(lianyin_local_ipc::contract::MusicCommand::Lyrics { music_id, limit, .. }) => {
            (vec!["music".into(), "lyrics".into(), music_id.to_string()], *limit)
        }
        CliCommand::Playlist(lianyin_local_ipc::contract::PlaylistCommand::Remote { endpoint_id, page }) => (
            vec![
                "playlist".into(),
                "remote".into(),
                "--endpoint-id".into(),
                endpoint_id.clone(),
            ],
            page.limit,
        ),
        CliCommand::Playback(PlaybackCommand::Collections(page)) => {
            (vec!["playback".into(), "collections".into()], page.limit)
        }
        CliCommand::Playback(PlaybackCommand::CollectionTracks {
            collection_id, limit, ..
        }) => (
            vec!["playback".into(), "collection-tracks".into(), collection_id.clone()],
            *limit,
        ),
        CliCommand::Queue(QueueCommand::List { limit, .. }) => {
            let mut words = vec!["queue".into(), "list".into()];
            option(&mut words, "--zone", Some(string(data, "/zone_id")?));
            option(
                &mut words,
                "--host",
                data.pointer("/target/host_endpoint_id").and_then(Value::as_str),
            );
            (words, *limit)
        }
        CliCommand::Queue(QueueCommand::Tracks { limit, .. }) => {
            let mut words = vec!["queue".into(), "tracks".into()];
            words.push(string(data, "/queue_id")?.into());
            option(
                &mut words,
                "--zone",
                data.pointer("/target/zone_id").and_then(Value::as_str),
            );
            option(
                &mut words,
                "--host",
                data.pointer("/target/host_endpoint_id").and_then(Value::as_str),
            );
            if let Some(version) = data.get("version") {
                option(&mut words, "--expected-version", Some(&serde_json::to_string(version)?));
            }
            (words, *limit)
        }
        CliCommand::Output(lianyin_local_ipc::contract::OutputCommand::List(page)) => {
            (vec!["output".into(), "list".into()], page.limit)
        }
        CliCommand::Output(lianyin_local_ipc::contract::OutputCommand::Pending(page)) => {
            (vec!["output".into(), "pending".into()], page.limit)
        }
        CliCommand::Zone(lianyin_local_ipc::contract::ZoneCommand::List(page)) => {
            (vec!["zone".into(), "list".into()], page.limit)
        }
        CliCommand::Zone(ZoneCommand::Directory { host, page }) => {
            let mut words = vec!["zone".into(), "directory".into()];
            if let Some(host) = host {
                words.extend(["--host".into(), host.to_string()]);
            }
            (words, page.limit)
        }
        CliCommand::Zone(ZoneCommand::Joined(page)) => (vec!["zone".into(), "joined".into()], page.limit),
        CliCommand::Zone(ZoneCommand::Pending(page)) => (vec!["zone".into(), "pending".into()], page.limit),
        CliCommand::Source(SourceCommand::List(page)) => (vec!["source".into(), "list".into()], page.limit),
        CliCommand::Source(SourceCommand::Browse { source_id, path, page }) => {
            let mut words = vec![
                "source".into(),
                "browse".into(),
                "--source-id".into(),
                source_id.clone(),
            ];
            option(&mut words, "--path", path.as_deref());
            (words, page.limit)
        }
        CliCommand::Library(LibraryCommand::List { ids, scope, limit, .. }) => {
            let mut words = vec!["library".into(), "list".into()];
            for id in ids {
                option(&mut words, "--id", Some(id));
            }
            match scope {
                LibraryListScope::Root => words.push("--root".into()),
                LibraryListScope::Parent { parent_id } => option(&mut words, "--parent", Some(parent_id)),
                LibraryListScope::Any => {}
            }
            (words, *limit)
        }
        CliCommand::Library(LibraryCommand::Tracks { library_id, limit, .. }) => {
            let mut words = vec!["library".into(), "tracks".into()];
            option(&mut words, "--library-id", library_id.as_deref());
            (words, *limit)
        }
        CliCommand::Library(LibraryCommand::Search {
            library_id,
            keyword,
            limit,
            ..
        }) => {
            let mut words = vec!["library".into(), "search".into()];
            option(&mut words, "--library-id", library_id.as_deref());
            option(&mut words, "--keyword", Some(keyword));
            (words, *limit)
        }
        CliCommand::Library(LibraryCommand::ScanStatus { limit, .. }) => {
            (vec!["library".into(), "scan-status".into()], *limit)
        }
        CliCommand::Subscription(SubscriptionCommand::Browse {
            endpoint_id,
            parent_id,
            page,
        }) => {
            let mut words = vec!["subscription".into(), "browse".into()];
            option(&mut words, "--endpoint-id", endpoint_id.as_deref());
            option(&mut words, "--parent", parent_id.as_deref());
            (words, page.limit)
        }
        CliCommand::Update(UpdateCommand::Diff { target, limit, .. }) => {
            let mut words = vec!["update".into(), "diff".into()];
            words.extend(target_words(target)?.map(str::to_owned));
            (words, *limit)
        }
        CliCommand::Node(NodeCommand::List(page)) => (vec!["node".into(), "list".into()], page.limit),
        CliCommand::Node(NodeCommand::Discover(page)) => (vec!["node".into(), "discover".into()], page.limit),
        CliCommand::Access(AccessCommand::Pending(page)) => (vec!["access".into(), "pending".into()], page.limit),
        _ => return Err(anyhow!("unexpected paginated command")),
    };
    words.extend(["--limit".into(), limit.to_string()]);
    if let Some(offset) = data.get("next_offset").and_then(Value::as_u64) {
        words.extend(["--offset".into(), offset.to_string()]);
    } else {
        let cursor = required(data, "/next_cursor")?;
        let token = match cursor.as_str() {
            Some(value) => value.to_owned(),
            None => format!("page:{}", URL_SAFE_NO_PAD.encode(serde_json::to_vec(cursor)?)),
        };
        words.extend(["--cursor".into(), token]);
    }
    if ctx.details {
        words.push("--details".into());
    }
    ctx.hint(lines, ctx.locale.text("Next page", "下一页"), &words);
    Ok(())
}

fn option(words: &mut Vec<String>, name: &str, value: Option<&str>) {
    if let Some(value) = value {
        words.extend([name.into(), value.into()]);
    }
}
