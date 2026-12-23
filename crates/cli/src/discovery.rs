//! Command syntax comes from Clap. Only the running host can report its capabilities.
use super::{execution, locale, output, render, service_status};
use clap::Command;
use lianyin_local_ipc::contract::{CLI_SCHEMA_VERSION, CliResponse};
use serde_json::{Value, json};
use std::{
    any::TypeId,
    io::{self, Write},
    process::ExitCode,
};
use uuid::Uuid;

fn describe(command: &Command) -> Value {
    json!({
        "name":command.get_name(),
        "help":command.get_about().map(ToString::to_string),
    })
}

fn argument(arg: &clap::Arg) -> Value {
    let parser = arg.get_value_parser();
    let choices: Vec<_> = parser
        .possible_values()
        .into_iter()
        .flatten()
        .filter(|v| !v.is_hide_set())
        .map(|v| v.get_name().to_owned())
        .collect();
    let ty = parser.type_id();
    let kind = if !arg.get_action().takes_values() {
        "flag"
    } else if ty == TypeId::of::<bool>() {
        "boolean"
    } else if !choices.is_empty() {
        "enum"
    } else if ty == TypeId::of::<std::path::PathBuf>() {
        "path"
    } else if ty == TypeId::of::<f32>() || ty == TypeId::of::<f64>() {
        "number"
    } else if [
        TypeId::of::<i32>(),
        TypeId::of::<i64>(),
        TypeId::of::<u8>(),
        TypeId::of::<u16>(),
        TypeId::of::<u32>(),
        TypeId::of::<u64>(),
        TypeId::of::<usize>(),
    ]
    .into_iter()
    .any(|t| ty == t)
    {
        "integer"
    } else {
        "string"
    };
    let mut result = json!({
        "name":arg.get_id().as_str(),
        "option":arg.get_long().map(|s|format!("--{s}")),
        "type":kind,
        "required":arg.is_required_set(),
        "global":arg.is_global_set(),
        "help":arg.get_help().map(ToString::to_string),
    });
    if !choices.is_empty() && arg.get_action().takes_values() {
        result["values"] = json!(choices);
    }
    if !arg.get_default_values().is_empty() && arg.get_action().takes_values() {
        result["defaults"] = json!(
            arg.get_default_values()
                .iter()
                .map(|v| v.to_string_lossy())
                .collect::<Vec<_>>()
        );
    }
    if matches!(arg.get_action(), clap::ArgAction::Append) || arg.get_num_args().is_some_and(|r| r.max_values() > 1) {
        result["multiple"] = true.into();
    }
    result
}

pub(super) fn commands(path: &[String], json: bool, ctx: &output::Context) -> ExitCode {
    let mut root = locale::command(ctx.locale);
    root.build();
    let mut node = &mut root;
    for segment in path {
        let Some(next) = node.find_subcommand_mut(segment).filter(|c| !c.is_hide_set()) else {
            return execution::invalid(
                &format!("{}: {segment}", ctx.locale.text("Unknown command", "未知命令")),
                json,
                ctx,
            );
        };
        node = next;
    }
    if !json {
        return if node.print_long_help().is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let mut data = describe(node);
    data["path"] = json!(path);
    data["usage"] = node.render_usage().to_string().into();
    // Required alternatives belong to the group, not to each individual flag.
    // Skip the unconstrained groups that Clap creates for flattened Args.
    let groups: Vec<_> = node
        .get_groups()
        .filter_map(|group| {
            let required = group.is_required_set();
            let multiple = group.clone().is_multiple();
            if !required && multiple {
                return None;
            }
            let members: Vec<_> = group.get_args().map(|arg| arg.as_str()).collect();
            if members.is_empty() {
                return None;
            }
            Some(json!({"arguments":members, "required":required, "multiple":multiple}))
        })
        .collect();
    if !groups.is_empty() {
        data["groups"] = groups.into();
    }
    data["commands"] = Value::Array(
        node.get_subcommands()
            .filter(|c| !c.is_hide_set() && c.get_name() != "help")
            .map(describe)
            .collect(),
    );
    data["arguments"] = Value::Array(
        node.get_arguments()
            .filter(|a| !a.is_hide_set() && !matches!(a.get_id().as_str(), "help" | "version"))
            .map(argument)
            .collect(),
    );
    render(CliResponse::success(Uuid::now_v7().to_string(), data), true, None, ctx)
}

pub(super) fn completions(shell: clap_complete::Shell, json: bool, ctx: &output::Context) -> ExitCode {
    let mut script = Vec::new();
    let program = ctx
        .program
        .as_deref()
        .and_then(|p| std::path::Path::new(p).file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("lianyinctl");
    clap_complete::generate(shell, &mut locale::command(ctx.locale), program, &mut script);
    if json {
        render(
            CliResponse::success(
                Uuid::now_v7().to_string(),
                json!({"script":String::from_utf8_lossy(&script)}),
            ),
            true,
            None,
            ctx,
        )
    } else if io::stdout().lock().write_all(&script).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

pub(super) async fn capabilities(json: bool, ctx: &output::Context) -> ExitCode {
    let host = service_status(Uuid::now_v7().to_string()).await;
    if !host.ok {
        return render(host, json, None, ctx);
    }
    let host = host.data.unwrap_or_default();
    let data = json!({
        "controller":{"version":lianyin_local_ipc::APP_VERSION,"ipc_version":CLI_SCHEMA_VERSION,
            "platform":std::env::consts::OS,"desktop_audio_routing":cfg!(feature="desktop-audio-routing")},
        "host":host,
    });
    if json {
        return render(CliResponse::success(Uuid::now_v7().to_string(), data), true, None, ctx);
    }
    let locale = ctx.locale;
    let unknown = locale.text("unknown", "未知");
    let routing = match host.pointer("/features/desktop_audio_routing").and_then(Value::as_bool) {
        Some(true) => locale.text("supported", "支持"),
        Some(false) => locale.text("unavailable", "不支持"),
        None => unknown,
    };
    if writeln!(
        io::stdout().lock(),
        "{} {} ({})\n{} {} · {}\n{} {}",
        locale.text("Controller", "控制器"),
        lianyin_local_ipc::APP_VERSION,
        std::env::consts::OS,
        locale.text("Host", "宿主"),
        host["host_kind"].as_str().unwrap_or("—"),
        host["phase"].as_str().unwrap_or(unknown),
        locale.text("Host desktop audio routing", "宿主桌面音频路由"),
        routing,
    )
    .is_ok()
    {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
