use super::*;
use lianyin_local_ipc::contract::{
    AccessCommand, NodeCommand, PairCommand, ServiceCommand, SettingsCommand, SetupCommand,
};
use lianyin_share::structs::bootstrap::{SetupPermissionEffectiveStatus, SetupPermissionKind, SetupPermissionState};

pub(super) fn render(lines: &mut Vec<String>, data: &Value, command: &CliCommand, ctx: &Context) -> Result<()> {
    match command {
        CliCommand::Service(ServiceCommand::Status | ServiceCommand::Retry { .. }) => {
            let phase = string(data, "/phase")?;
            let displayed = match phase {
                "ready" => ctx.locale.text("ready", "已就绪"),
                "setup_required" => ctx.locale.text("setup_required", "等待初始化"),
                "starting" => ctx.locale.text("starting", "正在启动"),
                "startup_failed" => ctx.locale.text("startup_failed", "启动失败"),
                "draining" => ctx.locale.text("draining", "正在关闭"),
                "stopped" => ctx.locale.text("stopped", "已停止"),
                other => other,
            };
            lines.push(message!(ctx, "Service: {displayed}", "服务：{displayed}"));
            field(ctx, lines, ctx.locale.text("Host", "宿主"), data, "/host_kind");
            if let Some(failure) = data.get("failure").filter(|v| !v.is_null()) {
                field(
                    ctx,
                    lines,
                    ctx.locale.text("Startup failed", "启动失败"),
                    failure,
                    "/technical_message",
                );
            }
            match phase {
                "setup_required" => ctx.hint(
                    lines,
                    ctx.locale.text("Set up this device", "初始化设备"),
                    ["setup", "status"],
                ),
                "starting" => ctx.hint(
                    lines,
                    ctx.locale.text("Check progress", "查看进度"),
                    ["service", "status"],
                ),
                "startup_failed" => {
                    let recovery = data.get("recovery_available").and_then(Value::as_bool).unwrap_or(false);
                    let actions = data.pointer("/failure/recovery_actions").and_then(Value::as_array);
                    if recovery && actions.is_some_and(|a| a.iter().any(|v| v == "EditPort")) {
                        ctx.hint(
                            lines,
                            ctx.locale.text("Retry with an automatic port", "自动分配端口并重试"),
                            ["service", "retry", "--port", "auto"],
                        );
                    } else if recovery && actions.is_some_and(|a| a.iter().any(|v| v == "Retry")) {
                        ctx.hint(
                            lines,
                            ctx.locale.text("Retry startup", "重试启动"),
                            ["service", "retry"],
                        );
                    } else {
                        ctx.hint(
                            lines,
                            ctx.locale.text(
                                "Stop before fixing the cause and restarting",
                                "停止服务后修正问题并重新启动",
                            ),
                            ["service", "stop"],
                        );
                    }
                }
                "stopped" => lines.push(
                    ctx.locale
                        .text("Start the backend with service start.", "运行以下命令启动后端。")
                        .into(),
                ),
                _ => {}
            }
            if phase == "stopped" {
                ctx.hint(lines, ctx.locale.text("Start", "启动"), ["service", "start"]);
            }
        }
        CliCommand::Service(ServiceCommand::Stop) => lines.push(ctx.locale.text("Shutting down.", "正在关闭。").into()),
        CliCommand::Setup(SetupCommand::Complete { .. }) => {
            lines.push(
                ctx.locale
                    .text("Setup saved. Starting the backend…", "初始化设置已保存，正在启动后端…")
                    .into(),
            );
            ctx.hint(
                lines,
                ctx.locale.text("Check progress", "查看进度"),
                ["service", "status"],
            );
        }
        CliCommand::Setup(SetupCommand::SetName { name }) => {
            lines.push(message!(ctx, "Name saved: {name}", "名称已保存：{name}"))
        }
        CliCommand::Setup(SetupCommand::SetSharing { enabled }) => lines.push(message!(
            ctx,
            "Sharing: {}",
            "共享：{}",
            if *enabled {
                ctx.locale.text("on", "开启")
            } else {
                ctx.locale.text("off", "关闭")
            }
        )),
        CliCommand::Setup(SetupCommand::SetPermission { kind, allowed }) => {
            lines.push(format!(
                "{}: {}",
                permission_name(*kind),
                if *allowed {
                    ctx.locale.text("allowed", "已允许")
                } else {
                    ctx.locale.text("declined", "已拒绝")
                }
            ));
        }
        CliCommand::Setup(SetupCommand::Status) => {
            if data["completed"].as_bool() == Some(true) {
                lines.push(ctx.locale.text("Setup complete.", "初始化已完成。").into());
                ctx.hint(lines, ctx.locale.text("Settings", "查看设置"), ["settings", "status"]);
                return Ok(());
            }
            field(ctx, lines, ctx.locale.text("Name", "名称"), data, "/display_name");
            field(ctx, lines, ctx.locale.text("Sharing", "共享"), data, "/sharing_enabled");
            let permissions: Vec<SetupPermissionState> = decode(required(data, "/permissions")?)?;
            for kind in [
                SetupPermissionKind::LocalNetwork,
                SetupPermissionKind::MediaNotifications,
                SetupPermissionKind::Storage,
            ] {
                let ready = permissions
                    .iter()
                    .any(|p| p.kind == kind && p.effective_status == SetupPermissionEffectiveStatus::Satisfied);
                let name = permission_name(kind);
                if ready {
                    lines.push(message!(ctx, "{name}: allowed", "{name}：已允许"));
                } else {
                    ctx.hint(
                        lines,
                        &message!(ctx, "Allow {name}", "允许 {name}"),
                        ["setup", "set-permission", "--kind", name, "--allow", "true"],
                    );
                }
            }
            ctx.hint(lines, ctx.locale.text("Read terms", "阅读条款"), ["setup", "terms"]);
            ctx.hint(
                lines,
                ctx.locale
                    .text("After accepting the terms, finish setup", "接受条款后完成初始化"),
                [
                    "setup",
                    "complete",
                    "--accept-license",
                    lianyin_share::license::LICENSE_VERSION,
                ],
            );
        }
        #[cfg(feature = "desktop-audio-routing")]
        CliCommand::Settings(SettingsCommand::Capture { .. }) => {
            use lianyin_share::structs::audio_input::{LocalAudioCapture, LocalCaptureStatus::*};
            let capture: LocalAudioCapture = decode(data)?;
            let status = match capture.status {
                Off => ctx.locale.text("System audio capture is off.", "本机音频捕获已关闭。"),
                Ready => ctx
                    .locale
                    .text("System audio capture is ready.", "本机音频捕获已就绪。"),
                WaitingForZone => ctx
                    .locale
                    .text("Waiting for a zone output.", "等待区域的音频输出就绪。"),
                NeedsAudioSession => ctx
                    .locale
                    .text("Start a PipeWire audio session.", "请启动 PipeWire 音频会话。"),
                NeedsVirtualOutput => ctx.locale.text(
                    "Enable Steam Streaming Speakers or install VB-CABLE: https://vb-audio.com/Cable/",
                    "请启用 Steam Streaming Speakers，或安装 VB-CABLE：https://vb-audio.com/Cable/",
                ),
                NeedsPermission => ctx.locale.text(
                    "Allow system audio recording in System Settings.",
                    "请在系统设置中允许录制系统音频。",
                ),
                Unsupported | Unavailable => ctx
                    .locale
                    .text("System audio capture is unavailable.", "当前无法使用本机音频捕获。"),
            };
            lines.push(status.into());
            if let Some(id) = capture.source.and_then(|s| s.default_zone_id) {
                let name = ctx.region_names.get(&id).unwrap_or(&id);
                lines.push(message!(ctx, "Output region: {name}", "输出区域：{name}"));
            }
        }
        CliCommand::Settings(_) => {
            field(ctx, lines, ctx.locale.text("Name", "名称"), data, "/display_name");
            if let Some(port) = data.get("fixed_listen_port") {
                let value = port
                    .as_u64()
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| ctx.locale.text("Automatic", "自动").to_string());
                lines.push(message!(ctx, "Listen port: {value}", "监听端口：{value}"));
            }
            if let Some(sharing) = data.get("sharing") {
                field(
                    ctx,
                    lines,
                    ctx.locale.text("Sharing preference", "共享设置"),
                    sharing,
                    "/enabled",
                );
                if let Some(port) = sharing.pointer("/runtime/Running/port").and_then(Value::as_u64) {
                    lines.push(message!(ctx, "Active port: {port}", "当前端口：{port}"));
                } else {
                    field(
                        ctx,
                        lines,
                        ctx.locale.text("Sharing runtime", "共享运行状态"),
                        sharing,
                        "/runtime",
                    );
                }
                if sharing.get("restart_required").and_then(Value::as_bool) == Some(true) {
                    lines.push(
                        ctx.locale
                            .text(
                                "Restart the backend to apply sharing settings.",
                                "重启后端以应用共享设置。",
                            )
                            .into(),
                    );
                    ctx.hint(lines, ctx.locale.text("Then check", "随后查看"), ["settings", "status"]);
                }
            }
            if let Some(policy) = data.get("catalog_update_policy").and_then(Value::as_str) {
                lines.push(message!(
                    ctx,
                    "Default update policy: {}",
                    "默认更新策略：{}",
                    policy.replace('_', "-")
                ));
            }
            if let Some(behavior) = data.get("file_playback_behavior").and_then(Value::as_str) {
                let behavior = if behavior == "overlay" {
                    ctx.locale.text("overlay", "叠加")
                } else {
                    ctx.locale.text("replace background", "替换背景")
                };
                lines.push(message!(ctx, "File playback: {behavior}", "文件播放：{behavior}"));
            }
            if let CliCommand::Settings(SettingsCommand::SetName { .. }) = command {
                lines.push(ctx.locale.text("Name saved.", "名称已保存。").into());
            }
        }
        CliCommand::Network(_) => network(lines, data, ctx),
        CliCommand::Storage(_) => storage(lines, data, ctx),
        CliCommand::Node(NodeCommand::Addresses) => {
            let addresses = array(data, "/addresses")?;
            if addresses.is_empty() {
                lines.push(
                    ctx.locale
                        .text("No pairing addresses available.", "暂无配对地址。")
                        .into(),
                );
            }
            lines.extend(addresses.iter().map(text));
        }
        CliCommand::Node(NodeCommand::Probe { .. }) => {
            lines.push(ctx.locale.text("Device reachable.", "设备可访问。").into())
        }
        CliCommand::Node(NodeCommand::Block { .. }) => {
            lines.push(ctx.locale.text("Device blocked.", "已屏蔽设备。").into())
        }
        CliCommand::Node(NodeCommand::Unblock { .. }) => {
            lines.push(ctx.locale.text("Device unblocked.", "已取消屏蔽。").into())
        }
        CliCommand::Node(NodeCommand::Nickname { .. }) => {
            lines.push(ctx.locale.text("Nickname saved.", "设备备注已保存。").into())
        }
        CliCommand::Node(NodeCommand::RemoveAddress { .. }) => {
            lines.push(ctx.locale.text("Address removed.", "已移除地址。").into())
        }
        CliCommand::Access(AccessCommand::Cancel { .. }) => {
            let message = if decode(required(data, "/cancelled")?)? {
                ctx.locale.text("Request withdrawn.", "请求已撤回。")
            } else {
                ctx.locale.text("Request is no longer pending.", "该请求已不在待办中。")
            };
            lines.push(message.into())
        }
        CliCommand::Access(AccessCommand::Relinquish { .. }) => {
            let message = if decode(required(data, "/relinquished")?)? {
                ctx.locale
                    .text("Incoming grant relinquished locally.", "本机已放弃对方授予的权限。")
            } else {
                ctx.locale
                    .text("No incoming grant to relinquish.", "本机没有来自该设备的授权。")
            };
            lines.push(message.into())
        }
        CliCommand::Access(AccessCommand::Update { .. }) => {
            lines.push(ctx.locale.text("Grant updated.", "已更新授予对方的权限。").into())
        }
        CliCommand::Node(NodeCommand::List(_) | NodeCommand::Discover(_)) => {
            let items = array(data, "/items")?;
            if items.is_empty() {
                lines.push(ctx.locale.text("No devices found.", "未发现设备。").into());
            }
            for item in items {
                node(lines, item, ctx)?;
            }
            page_footer(lines, data, command, ctx)?;
            if matches!(command, CliCommand::Node(NodeCommand::Discover(_))) && !items.is_empty() {
                ctx.hint(
                    lines,
                    ctx.locale.text("Request activation", "请求代激活"),
                    ["account", "activate", "--via", "<HELPER-ID>"],
                );
            }
        }
        CliCommand::Node(NodeCommand::Connect { .. }) => {
            field(ctx, lines, ctx.locale.text("Connection", "连接"), data, "/status");
            if let Some(item) = data.get("client_info").filter(|v| !v.is_null()) {
                node(lines, item, ctx)?;
            }
            ctx.hint(lines, ctx.locale.text("Devices", "设备列表"), ["node", "list"]);
        }
        CliCommand::Pair(PairCommand::Start { endpoint_id }) => {
            if data["already_bound"].as_bool() == Some(true) {
                lines.push(message!(
                    ctx,
                    "Device {endpoint_id} is already paired.",
                    "设备 {endpoint_id} 已绑定。"
                ));
                return Ok(());
            }
            lines.push(message!(
                ctx,
                "Pairing device: {endpoint_id}",
                "正在配对设备：{endpoint_id}"
            ));
            field(
                ctx,
                lines,
                ctx.locale.text("Request", "请求"),
                data,
                "/session/request_id",
            );
            field(
                ctx,
                lines,
                ctx.locale.text("Session", "会话"),
                data,
                "/session/pairing_session_id",
            );
            ctx.hint(
                lines,
                ctx.locale.text("Pairing requests", "配对请求"),
                ["access", "pending"],
            );
        }
        CliCommand::Pair(PairCommand::Confirm {
            endpoint_id,
            request_id,
            session_id,
        }) => {
            lines.push(message!(
                ctx,
                "Confirmed on this device for {endpoint_id}.",
                "本机已确认设备 {endpoint_id}。"
            ));
            ctx.hint(
                lines,
                ctx.locale.text("Check pairing", "查看配对状态"),
                [
                    "pair",
                    "status",
                    "--endpoint-id",
                    endpoint_id,
                    "--request-id",
                    request_id,
                    "--session-id",
                    session_id,
                ],
            );
        }
        CliCommand::Pair(PairCommand::Continue { .. }) => {
            field(
                ctx,
                lines,
                ctx.locale.text("Request", "请求"),
                data,
                "/session/request_id",
            );
            field(
                ctx,
                lines,
                ctx.locale.text("Session", "会话"),
                data,
                "/session/pairing_session_id",
            );
            ctx.hint(
                lines,
                ctx.locale.text("Pairing requests", "配对请求"),
                ["access", "pending"],
            );
        }
        CliCommand::Pair(PairCommand::Status { .. }) => {
            if data["status"].is_null() {
                lines.push(
                    ctx.locale
                        .text(
                            "No status is available for this pairing session.",
                            "查不到本轮配对的状态。",
                        )
                        .into(),
                );
            } else {
                field(
                    ctx,
                    lines,
                    ctx.locale.text("Pairing status", "配对状态"),
                    data,
                    "/status",
                );
            }
        }
        CliCommand::Pair(PairCommand::Cancel { endpoint_id, .. }) => lines.push(message!(
            ctx,
            "Pairing cancelled: {endpoint_id}",
            "已取消配对：{endpoint_id}"
        )),
        CliCommand::Access(AccessCommand::Pending(_)) => {
            let items = array(data, "/requests")?;
            if items.is_empty() {
                lines.push(ctx.locale.text("No pending requests.", "暂无待处理请求。").into());
            }
            for item in items {
                access::pending(lines, item, ctx)?;
            }
            page_footer(lines, data, command, ctx)?;
        }
        CliCommand::Access(AccessCommand::Request { endpoint_id, .. }) => {
            lines.push(message!(
                ctx,
                "Access requested from: {endpoint_id}",
                "已向此设备申请访问：{endpoint_id}"
            ));
            ctx.hint(
                lines,
                ctx.locale.text("Check request", "查看请求"),
                ["access", "pending"],
            );
        }
        CliCommand::Access(AccessCommand::Approve { request_id, .. }) => lines.push(message!(
            ctx,
            "Access approved: {request_id}",
            "已批准访问：{request_id}"
        )),
        CliCommand::Access(AccessCommand::Reject { request_id }) => lines.push(message!(
            ctx,
            "Access request rejected: {request_id}",
            "已拒绝访问请求：{request_id}"
        )),
        CliCommand::Access(AccessCommand::Revoke { endpoint_id }) => lines.push(message!(
            ctx,
            "Access revoked: {endpoint_id}",
            "已撤销访问权限：{endpoint_id}"
        )),
        CliCommand::Playback(_) | CliCommand::Queue(_) | CliCommand::Output(_) | CliCommand::Zone(_) => {
            unreachable!("playback presentation owns these commands")
        }
        CliCommand::Commercial(_) => unreachable!("account presentation owns these commands"),
        CliCommand::Service(ServiceCommand::LogLevel { .. }) | CliCommand::Node(NodeCommand::Identity) => {
            record(ctx, lines, data)
        }
        CliCommand::Music(_)
        | CliCommand::Playlist(_)
        | CliCommand::Resource(_)
        | CliCommand::Source(_)
        | CliCommand::Library(_)
        | CliCommand::Subscription(_)
        | CliCommand::Update(_) => {
            unreachable!("catalog presentation owns these commands")
        }
    }
    Ok(())
}

fn permission_name(kind: SetupPermissionKind) -> &'static str {
    match kind {
        SetupPermissionKind::LocalNetwork => "local-network",
        SetupPermissionKind::MediaNotifications => "media-notifications",
        SetupPermissionKind::Storage => "storage",
        SetupPermissionKind::BluetoothConnect => "bluetooth-connect",
        SetupPermissionKind::DeviceNameSuggestion => "device-name-suggestion",
    }
}

fn node(lines: &mut Vec<String>, item: &Value, ctx: &Context) -> Result<()> {
    lines.push(format!(
        "{}  {}",
        string(item, "/endpoint_id")?,
        string(item, "/display_name")?
    ));
    field(
        ctx,
        lines,
        ctx.locale.text("  Nickname", "  备注名称"),
        item,
        "/nickname",
    );
    field(
        ctx,
        lines,
        ctx.locale.text("  Reachable", "  可连接"),
        item,
        "/is_reachable",
    );
    field(
        ctx,
        lines,
        ctx.locale.text("  Relationship", "  关系"),
        item,
        "/relationship_view/facts/kinds",
    );
    field(
        ctx,
        lines,
        ctx.locale.text("  Granted permissions", "  已授予权限"),
        item,
        "/granted_permissions",
    );
    field(
        ctx,
        lines,
        ctx.locale.text("  Remote permissions", "  远端权限"),
        item,
        "/remote_permissions",
    );
    Ok(())
}

fn network(lines: &mut Vec<String>, data: &Value, ctx: &Context) {
    field(
        ctx,
        lines,
        ctx.locale.text("Network services", "网络服务"),
        data,
        "/enabled",
    );
    if let Some(runtime) = data.get("runtime") {
        let port = runtime
            .pointer("/Running/port")
            .map(text)
            .unwrap_or_else(|| ctx.locale.text("disabled", "未监听").into());
        lines.push(message!(ctx, "Listening: {port}", "实际监听：{port}"));
    }
    for (key, title) in [
        ("active", ctx.locale.text("In use", "当前生效")),
        ("saved", ctx.locale.text("Saved", "已保存")),
    ] {
        let prefs = &data[key];
        if !prefs.is_object() {
            continue;
        }
        let port = prefs["fixed_listen_port"]
            .as_u64()
            .map(|n| n.to_string())
            .unwrap_or_else(|| ctx.locale.text("auto", "自动").into());
        let nat = display_value(ctx, &prefs["nat"]);
        let algorithm = text(&prefs["congestion"]);
        lines.push(message!(
            ctx,
            "{title}: port {port} · NAT {nat} · {algorithm}",
            "{title}：端口 {port} · NAT {nat} · {algorithm}"
        ));
    }
    field(
        ctx,
        lines,
        ctx.locale.text("IP history probe", "历史地址探测"),
        data,
        "/ip_history_probe",
    );
    if let Some(value) = data["relay"].as_str() {
        let state = match value {
            "Disabled" => ctx.locale.text("disabled", "未启用"),
            "Connecting" => ctx.locale.text("connecting", "连接中"),
            "Connected" => ctx.locale.text("connected", "已连接"),
            _ => ctx.locale.text("unavailable", "不可用"),
        };
        lines.push(message!(ctx, "Relay: {state}", "跨网服务：{state}"));
    }
    if data["restart_required"] == true {
        ctx.hint(
            lines,
            ctx.locale.text("Restart to apply", "重启后生效"),
            ["service", "restart", "--wait"],
        );
    }
}

fn storage(lines: &mut Vec<String>, data: &Value, ctx: &Context) {
    if let Ok(retention) = decode::<AudioRetention>(&data["audio_retention"]) {
        let label = retention_label(ctx, retention);
        lines.push(message!(
            ctx,
            "Network audio retention: {label}",
            "网络音频留存：{label}"
        ));
        if retention == AudioRetention::Save && data["main_shared"] == true {
            lines.push(
                ctx.locale
                    .text("Saved files are shared with the main library.", "保存后随主库共享。")
                    .into(),
            );
        }
    } else {
        field(
            ctx,
            lines,
            ctx.locale.text("Keep audio in main library", "音频长期保存到主库"),
            data,
            "/solidify",
        );
    }
    for (path, en, zh) in [
        ("/music_count", "Tracks", "曲目"),
        ("/library_count", "Libraries", "音乐库"),
        ("/playlist_count", "Playlists", "歌单"),
        ("/main_library_audio/files", "Main library files", "主库音频文件"),
        ("/main_library_audio/bytes", "Main library bytes", "主库音频字节"),
        ("/audio_cache/files", "Cached audio files", "缓存音频文件"),
        ("/audio_cache/bytes", "Cached audio bytes", "缓存音频字节"),
        ("/cover_cache_size_bytes", "Cached cover bytes", "封面缓存字节"),
        ("/automatic_fetch", "Fetch auxiliary resources", "自动获取辅助资源"),
        ("/retain_covers", "Keep referenced covers", "保留引用封面"),
        ("/deleted_files", "Deleted files", "已删除文件"),
        ("/deleted_bytes", "Deleted bytes", "已删除字节"),
        ("/busy", "Busy", "占用中"),
        ("/changed", "Changed", "已变化"),
        ("/missing", "Missing", "已不存在"),
        ("/failed", "Failed", "失败"),
    ] {
        field(ctx, lines, ctx.locale.text(en, zh), data, path);
    }
}
