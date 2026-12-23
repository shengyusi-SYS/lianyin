//! A read-only projection of existing status queries; no separate health state.
use super::output;
use anyhow::{Context as _, Result};
use lianyin_local_ipc::contract::{
    CliCommand, CliResponse, CommercialCommand, LibraryCommand, LibraryListScope, PlaybackCommand, ServiceCommand,
    SettingsCommand, UpdateCommand,
};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    process::ExitCode,
};

pub(super) async fn run(ctx: &output::Context, json_output: bool) -> ExitCode {
    let service = super::service_status(uuid::Uuid::now_v7().to_string()).await;
    let ready = service.data.as_ref().and_then(|v| v["phase"].as_str()) == Some("ready");
    let mut data = json!({"data_dir": lianyin_share::data_dir(), "service": service});
    if ready {
        let (libraries, settings, account, playback) = tokio::join!(
            query(CliCommand::Library(LibraryCommand::List {
                ids: vec![],
                scope: LibraryListScope::Root,
                cursor: None,
                limit: 20
            })),
            query(CliCommand::Settings(SettingsCommand::Status)),
            query(CliCommand::Commercial(CommercialCommand::Status)),
            query(CliCommand::Playback(PlaybackCommand::Status { zone: None, host: None })),
        );
        let mut updates = serde_json::Map::new();
        if let Some(items) = libraries.data.as_ref().and_then(|v| v["items"].as_array()) {
            let requests = items
                .iter()
                .filter(|item| !item["private"]["external"].is_null() || !item["private"]["source"].is_null())
                .filter_map(|item| item["meta"]["id"].as_str())
                .map(|id| async move {
                    let response = query(CliCommand::Update(UpdateCommand::Status {
                        target: lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::Library(id.to_owned()),
                    }))
                    .await;
                    (id.to_owned(), json!(response))
                });
            updates.extend(futures_util::future::join_all(requests).await);
        }
        data["updates"] = Value::Object(updates);
        data["libraries"] = json!(libraries);
        data["settings"] = json!(settings);
        data["account"] = json!(account);
        data["playback"] = json!(playback);
    }
    data["partial"] = json!(
        ["service", "libraries", "settings", "account", "playback"]
            .iter()
            .any(|key| data.get(key).is_some_and(|v| v["ok"] == false))
            || data["updates"]
                .as_object()
                .is_some_and(|updates| updates.values().any(|v| v["ok"] == false))
    );
    if json_output {
        let partial = data["partial"] == true;
        let exit = super::render(
            CliResponse::success(uuid::Uuid::now_v7().to_string(), data),
            true,
            None,
            ctx,
        );
        return if exit == ExitCode::SUCCESS && partial {
            ExitCode::from(3)
        } else {
            exit
        };
    }
    match write(&mut io::stdout().lock(), &data, ctx) {
        Ok(()) => {
            if data["partial"] == true {
                ExitCode::from(3)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(error) => super::terminal::failure(error, false, ctx),
    }
}

async fn query(command: CliCommand) -> CliResponse {
    super::send_cli_command(uuid::Uuid::now_v7().to_string(), command).await
}

fn write(out: &mut impl Write, data: &Value, ctx: &output::Context) -> Result<()> {
    if ctx.details {
        writeln!(
            out,
            "{}: {}",
            ctx.locale.text("Data directory", "数据目录"),
            data["data_dir"].as_str().context("missing data directory")?
        )?;
    }
    let service: CliResponse = serde_json::from_value(data["service"].clone())?;
    let command = CliCommand::Service(ServiceCommand::Status);
    let exit = if ctx.details || service.data.as_ref().and_then(|v| v["phase"].as_str()) != Some("ready") {
        output::write_response(out, &mut io::stderr().lock(), &service, false, Some(&command), ctx)
    } else {
        0
    };
    if exit != 0 || service.data.as_ref().and_then(|v| v["phase"].as_str()) != Some("ready") {
        return Ok(());
    }
    if let Some(playback) = data.get("playback") {
        if playback["ok"] == true {
            output::write_playback_status(out, &playback["data"], ctx)?;
        } else {
            writeln!(
                out,
                "{}: {}",
                ctx.locale.text("Playback unavailable", "播放状态不可用"),
                playback["error"]["message"].as_str().unwrap_or("unknown")
            )?;
        }
    }
    if !crate::LOCAL_PREVIEW {
        for (key, label) in [
            ("settings", ctx.locale.text("Sharing", "共享")),
            ("account", ctx.locale.text("Activation", "激活")),
        ] {
            let section = &data[key];
            if section["ok"] != true {
                writeln!(
                    out,
                    "{label}: {} — {}",
                    ctx.locale.text("unavailable", "不可用"),
                    section["error"]["message"].as_str().unwrap_or("unknown")
                )?;
                continue;
            }
            let value = &section["data"];
            if !ctx.details && !(key == "settings" && value["sharing"]["restart_required"] == true) {
                continue;
            }
            let summary = if key == "settings" {
                if value["sharing"]["restart_required"] == true {
                    ctx.locale.text("restart required", "等待重启生效")
                } else if value["sharing"]["enabled"] == true {
                    ctx.locale.text("on", "已开启")
                } else {
                    ctx.locale.text("off", "已关闭")
                }
            } else if value["access"] == "active" {
                ctx.locale.text("active", "已激活")
            } else {
                ctx.locale.text("local use", "本机使用")
            };
            writeln!(out, "{label}: {summary}")?;
        }
    }
    let libraries = &data["libraries"];
    if libraries["ok"] != true {
        writeln!(
            out,
            "{}: {}",
            ctx.locale.text("Libraries unavailable", "曲库不可用"),
            libraries["error"]["message"].as_str().unwrap_or("unknown")
        )?;
        return Ok(());
    }
    let items = libraries["data"]["items"].as_array().context("missing libraries")?;
    if ctx.details {
        writeln!(out, "{}:", ctx.locale.text("Libraries", "曲库"))?;
    } else {
        writeln!(
            out,
            "{}: {}{}",
            ctx.locale.text("Libraries", "曲库"),
            items.len(),
            if libraries["data"]["has_more"] == true { "+" } else { "" }
        )?;
    }
    for item in items {
        let name = item["meta"]["name"].as_str().context("missing library name")?;
        let count = item["stats"]["music_count"].as_u64().context("missing library count")?;
        let active = item["private"]["is_scanning"] == true || item["private"]["scrape_ready"] == false;
        if ctx.details || active {
            writeln!(
                out,
                "  {name} · {count} {}{}",
                ctx.locale.text("tracks", "首"),
                if active {
                    ctx.locale.text(" · processing", " · 正在处理")
                } else {
                    ""
                }
            )?;
        }
        if let Some(update) = item["meta"]["id"].as_str().and_then(|id| data["updates"].get(id)) {
            if update["ok"] != true {
                writeln!(
                    out,
                    "    {name} · {}: {}",
                    ctx.locale.text("Update unavailable", "更新状态不可用"),
                    update["error"]["message"].as_str().unwrap_or("unknown")
                )?;
            } else if !update["data"].is_null() {
                use lianyin_share::structs::catalog_metadata::CatalogUpdatePhase;
                let summary: lianyin_local_ipc::contract::CatalogUpdateSummary =
                    serde_json::from_value(update["data"].clone())?;
                let display = match summary.phase {
                    CatalogUpdatePhase::Fetching => ctx.locale.text("Updating", "正在更新"),
                    CatalogUpdatePhase::Reviewing => ctx.locale.text("Waiting for a decision", "等待确认资料变化"),
                    CatalogUpdatePhase::Finished if !summary.is_partial() => continue,
                    CatalogUpdatePhase::Finished | CatalogUpdatePhase::Aborted => {
                        output::write_update_summary(out, &summary, ctx)?;
                        continue;
                    }
                };
                writeln!(out, "    {name} · {display}")?;
                if summary.phase == CatalogUpdatePhase::Reviewing {
                    writeln!(
                        out,
                        "    {}",
                        ctx.command(["update", "wait", "--library-id", item["meta"]["id"].as_str().unwrap()])
                    )?;
                }
            }
        }
    }
    let (label, words) = if items.is_empty() {
        (ctx.locale.text("Add music", "添加曲库"), vec!["library", "add"])
    } else if libraries["data"]["has_more"] == true {
        (ctx.locale.text("More libraries", "更多曲库"), vec!["library", "list"])
    } else if !crate::LOCAL_PREVIEW && data["settings"]["data"]["sharing"]["restart_required"] == true {
        (
            ctx.locale.text("Apply sharing setting", "应用共享设置"),
            vec!["service", "restart"],
        )
    } else {
        (ctx.locale.text("Manage libraries", "管理曲库"), vec!["library", "list"])
    };
    writeln!(out, "{label}: {}", ctx.command(words))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_local_ipc::contract::{CliError, CliErrorCode};

    #[test]
    fn cli_connect_flow_overview_retains_incomplete_update_recovery() {
        use lianyin_local_ipc::contract::CatalogUpdateSummary;
        use lianyin_share::structs::catalog_metadata::*;
        let mut summary = CatalogUpdateSummary {
            operation_id: "operation-a".into(),
            request_id: "request-a".into(),
            target: CatalogUpdateTarget::Library("library-a".into()),
            display_name: "Fixture".into(),
            source: CatalogUpdateSource::Peer {
                endpoint_id: "peer-a".into(),
            },
            revision: 1,
            phase: CatalogUpdatePhase::Finished,
            counts: CatalogUpdateCounts::default(),
            enumeration_complete: true,
            failure: None,
            differences_count: 0,
            failed_scopes: vec![],
        };
        let mut data = json!({
            "data_dir": "/synthetic/profile",
            "service": CliResponse::success("service", json!({"phase":"ready", "host_kind":"headless"})),
            "settings": CliResponse::success("settings", json!({"sharing":{"enabled":false}})),
            "account": CliResponse::success("account", json!({"access":"local_only"})),
            "libraries": CliResponse::success("libraries", json!({"items":[{"meta":{"id":"library-a","name":"Fixture"},"stats":{"music_count":1}}]}))
        });
        for (phase, incomplete, failure, expected) in [
            (CatalogUpdatePhase::Finished, false, None, None),
            (
                CatalogUpdatePhase::Finished,
                true,
                None,
                Some("update retry --operation-id operation-a"),
            ),
            (
                CatalogUpdatePhase::Aborted,
                true,
                Some(CatalogUpdateFailure::SourceUnavailable),
                Some("update start --library-id library-a"),
            ),
        ] {
            summary.phase = phase;
            summary.enumeration_complete = !incomplete;
            summary.failure = failure;
            data["updates"] = json!({"library-a": CliResponse::success("update", json!(summary))});
            let mut rendered = Vec::new();
            write(&mut rendered, &data, &output::Context::default()).unwrap();
            let rendered = String::from_utf8(rendered).unwrap();
            match expected {
                Some(command) => assert!(rendered.contains(command), "{rendered}"),
                None => assert!(!rendered.contains("Finished")),
            }
            if failure.is_some() {
                assert!(rendered.contains("Source unavailable"));
            }
        }
    }

    #[test]
    fn cli_connect_flow_overview_keeps_failed_library_query_distinct_from_empty() {
        let data = json!({
            "data_dir": "/synthetic/profile",
            "service": CliResponse::success("service", json!({"phase":"ready", "host_kind":"headless"})),
            "settings": CliResponse::success("settings", json!({"sharing":{"enabled":false,"restart_required":false}})),
            "account": CliResponse::success("account", json!({"access":"local_only"})),
            "libraries": CliResponse::failure("libraries", CliError::new(CliErrorCode::BackendError, "fixture query unavailable"))
        });
        let mut output = Vec::new();
        write(&mut output, &data, &output::Context::default()).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("fixture query unavailable"));
        assert!(!output.contains("0 tracks"));
        assert!(!output.contains("library add"));
    }
}
