//! Human device selection and relationship steps, using the existing CLI contracts.
use super::{
    output,
    terminal::{RequestFailed, Terminal, query},
};
use anyhow::{Context as _, Result, bail, ensure};
use lianyin_local_ipc::contract::{
    AccessCommand, CliCommand, CollectionPage, NodeCommand, PairCommand, SettingsCommand, SubscriptionCommand,
};
use lianyin_share::pairing_target::PairingTarget;
use lianyin_share::structs::{
    commercial_authorization::DiscoveryCandidateInfo,
    identity::PeerRelationViewKind,
    invoke::{
        DiscoveredClientInfo, PairingComparisonView, PairingRecovery, PairingSessionRef, PairingStatus,
        PendingCounterpartyDisplay, PendingRequestInfo, PendingRequestKind,
    },
    permission::Permissions,
};
use std::{
    future::Future,
    io::{self, Write},
    time::Duration,
};

#[path = "connect_flow/account.rs"]
mod account;

fn page(cursor: Option<String>) -> CollectionPage {
    CollectionPage { cursor, limit: 50 }
}

pub(super) async fn known_peer_names() -> Result<std::collections::HashMap<String, String>> {
    let mut cursor = None;
    let mut names = std::collections::HashMap::new();
    loop {
        let data = query(CliCommand::Node(NodeCommand::List(page(cursor)))).await?;
        let peers: Vec<DiscoveredClientInfo> = serde_json::from_value(data["items"].clone())?;
        for peer in peers {
            let name = if peer.nickname.trim().is_empty() {
                peer.display_name
            } else {
                peer.nickname
            };
            if !name.trim().is_empty() {
                names.insert(peer.endpoint_id, name);
            }
        }
        cursor = data["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            return Ok(names);
        }
    }
}

pub(super) async fn pair(ctx: &output::Context, endpoint: Option<&str>) -> Result<()> {
    pair_device(&mut Terminal::new(ctx.locale), ctx, endpoint, true).await
}

pub(super) async fn pair_with(terminal: &mut Terminal, ctx: &output::Context, endpoint: Option<&str>) -> Result<()> {
    pair_device(terminal, ctx, endpoint, false).await
}

async fn pair_device(
    terminal: &mut Terminal,
    ctx: &output::Context,
    endpoint: Option<&str>,
    explicit: bool,
) -> Result<()> {
    network(terminal, ctx).await?;
    account::ensure_active(terminal, ctx).await?;
    let endpoint = match endpoint {
        Some(id) => PairingTarget::parse_device_id(id)?.to_string(),
        None => match select(terminal).await? {
            Some(id) => id,
            None => return Ok(()),
        },
    };
    let message = if explicit {
        if start_or_resume_pairing(terminal, ctx, &endpoint).await? {
            ctx.locale.text("Paired.", "已配对。")
        } else {
            ctx.locale.text("This device is already paired.", "此设备已绑定。")
        }
    } else {
        relation(terminal, ctx, &endpoint, true).await?;
        ctx.locale.text("Paired.", "已配对。")
    };
    writeln!(io::stdout(), "{message}")?;
    Ok(())
}

pub(super) async fn output_access(terminal: &mut Terminal, ctx: &output::Context, endpoint: &str) -> Result<()> {
    network(terminal, ctx).await?;
    account::ensure_active(terminal, ctx).await?;
    let required = Permissions::SYS_GROUPING | Permissions::HW_CONTROL;
    let current = peer(endpoint).await?;
    if current.as_ref().is_some_and(|peer| {
        peer.relationship_view
            .facts
            .effective_remote_permissions
            .is_some_and(|permissions| permissions.contains(required))
    }) {
        return Ok(());
    }
    if current.as_ref().is_some_and(|peer| has_access(peer, true)) {
        bail!(
            "{}",
            ctx.locale.text(
                "Enable grouping and audio control for this device on the other device.",
                "请在对端为本设备开启编组和音频控制权限。"
            )
        );
    }
    if !terminal
        .yes(
            "Pair with this device to use its output? (y/n)",
            "配对此设备以使用它的输出？(y/n)",
            Some(true),
        )
        .await?
    {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    relation(terminal, ctx, endpoint, true).await
}

pub(super) async fn library(terminal: &mut Terminal, ctx: &output::Context) -> Result<Option<CliCommand>> {
    network(terminal, ctx).await?;
    account::ensure_active(terminal, ctx).await?;
    let endpoint = match select(terminal).await? {
        Some(id) => id,
        None => return Ok(None),
    };
    if !peer(&endpoint)
        .await?
        .as_ref()
        .is_some_and(|peer| has_access(peer, false))
    {
        loop {
            let choice = terminal
                .ask(
                    "1 Pair my devices, 2 Request library access",
                    "1 配对自己的设备，2 申请曲库访问",
                    Some("1"),
                )
                .await?;
            match choice.as_str() {
                "1" => {
                    relation(terminal, ctx, &endpoint, true).await?;
                    break;
                }
                "2" => {
                    relation(terminal, ctx, &endpoint, false).await?;
                    break;
                }
                _ => {}
            }
        }
    }
    let mut parent = None;
    let mut parents = Vec::new();
    let mut cursor = None;
    let mut previous = Vec::new();
    loop {
        let data = query(CliCommand::Subscription(SubscriptionCommand::Browse {
            endpoint_id: Some(endpoint.clone()),
            parent_id: parent.clone(),
            page: page(cursor.clone()),
        }))
        .await?;
        let entries = data["items"].as_array().context("missing remote libraries")?;
        let libraries: Vec<_> = entries
            .iter()
            .filter_map(|entry| {
                if parent.is_some() {
                    Some(entry)
                } else {
                    entry.get("library")
                }
            })
            .collect();
        let labels = libraries
            .iter()
            .map(|library| {
                Ok((
                    library["meta"]["id"]
                        .as_str()
                        .context("missing remote library identity")?
                        .to_owned(),
                    library["meta"]["name"]
                        .as_str()
                        .context("missing remote library name")?
                        .to_owned(),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        for (index, label) in super::terminal::distinct_labels(&labels, ctx.details)
            .iter()
            .enumerate()
        {
            writeln!(io::stdout(), "{}. {}", index + 1, label)?;
        }
        if libraries.is_empty() {
            writeln!(
                io::stdout(),
                "{}",
                terminal
                    .locale
                    .text("No shared libraries in this scope.", "当前范围没有共享曲库。")
            )?;
        }
        if parent.is_some() {
            writeln!(
                io::stdout(),
                "{}",
                terminal
                    .locale
                    .text("0 Subscribe to this library · p Parent", "0 订阅当前曲库 · p 上级")
            )?;
        }
        if data["next_cursor"].is_string() {
            writeln!(io::stdout(), "{}", terminal.locale.text("n Next page", "n 下一页"))?;
        }
        if !previous.is_empty() {
            writeln!(io::stdout(), "{}", terminal.locale.text("b Previous page", "b 上一页"))?;
        }
        let choice = terminal
            .ask("Library (number, or q to finish)", "曲库（编号，q 结束）", None)
            .await?;
        match choice.as_str() {
            "q" => return Ok(None),
            "n" if data["next_cursor"].is_string() => {
                previous.push(cursor.clone());
                cursor = data["next_cursor"].as_str().map(str::to_owned);
            }
            "b" if !previous.is_empty() => cursor = previous.pop().unwrap(),
            "p" if parent.is_some() => {
                parent = parents.pop().flatten();
                cursor = None;
                previous.clear();
            }
            "0" if parent.is_some() => {
                return Ok(Some(CliCommand::Subscription(SubscriptionCommand::Add {
                    endpoint_id: endpoint,
                    library_id: parent.unwrap(),
                })));
            }
            _ => {
                if let Some(item) = choice
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| libraries.get(n))
                {
                    let id = item["meta"]["id"]
                        .as_str()
                        .context("missing remote library identity")?
                        .to_owned();
                    if item["stats"]["children_count"].as_u64().unwrap_or(0) > 0 {
                        parents.push(parent);
                        parent = Some(id);
                        cursor = None;
                        previous.clear();
                    } else {
                        return Ok(Some(CliCommand::Subscription(SubscriptionCommand::Add {
                            endpoint_id: endpoint,
                            library_id: id,
                        })));
                    }
                }
            }
        }
    }
}

async fn network(terminal: &mut Terminal, ctx: &output::Context) -> Result<()> {
    let mut data = query(CliCommand::Settings(SettingsCommand::Status)).await?;
    if data["sharing"]["enabled"] != true {
        if !terminal
            .yes("Enable network sharing? (y/n)", "启用网络共享？(y/n)", Some(true))
            .await?
        {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        query(CliCommand::Settings(SettingsCommand::SetSharing { enabled: true })).await?;
        data = query(CliCommand::Settings(SettingsCommand::Status)).await?;
    }
    if data["sharing"]["restart_required"] == true {
        if !terminal
            .yes(
                "Restart this host to apply sharing? (y/n)",
                "重启当前宿主以应用共享设置？(y/n)",
                Some(true),
            )
            .await?
        {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        let response = super::host::run(super::host::Action::Restart, ctx).await;
        if !response.ok {
            return Err(RequestFailed(response).into());
        }
    }
    Ok(())
}

async fn select(terminal: &mut Terminal) -> Result<Option<String>> {
    let mut cursor = None;
    let mut known = false;
    let mut previous = Vec::new();
    loop {
        let command = if known {
            NodeCommand::List(page(cursor.clone()))
        } else {
            NodeCommand::Discover(page(cursor.clone()))
        };
        let data = query(CliCommand::Node(command)).await?;
        let peers: Vec<DiscoveryCandidateInfo> = serde_json::from_value(data["items"].clone())?;
        for (index, peer) in peers.iter().enumerate() {
            writeln!(
                io::stdout(),
                "{}. {} ({})",
                index + 1,
                peer.display_name,
                peer.endpoint_id
            )?;
        }
        writeln!(
            io::stdout(),
            "{}",
            terminal.locale.text(
                "0 Enter device ID or address · r Refresh · k Known devices · d Discover · q Back",
                "0 输入设备 ID 或地址 · r 刷新 · k 已有设备 · d 发现 · q 返回"
            )
        )?;
        if data["next_cursor"].is_string() {
            writeln!(io::stdout(), "{}", terminal.locale.text("n Next page", "n 下一页"))?;
        }
        if !previous.is_empty() {
            writeln!(io::stdout(), "{}", terminal.locale.text("b Previous page", "b 上一页"))?;
        }
        match terminal.ask("Device", "设备", None).await?.as_str() {
            "q" => return Ok(None),
            "r" => {
                cursor = None;
                previous.clear();
            }
            "k" => {
                known = true;
                cursor = None;
                previous.clear();
            }
            "d" => {
                known = false;
                cursor = None;
                previous.clear();
            }
            "n" if data["next_cursor"].is_string() => {
                previous.push(cursor.clone());
                cursor = data["next_cursor"].as_str().map(str::to_owned);
            }
            "b" if !previous.is_empty() => cursor = previous.pop().unwrap(),
            "0" => {
                let input = terminal
                    .ask("Device ID or host:port", "设备 ID 或主机:端口", None)
                    .await?;
                if let Ok(endpoint) = PairingTarget::parse_device_id(&input) {
                    return Ok(Some(endpoint.to_string()));
                }
                let connected = query(CliCommand::Node(NodeCommand::Connect { address: input })).await?;
                return Ok(Some(
                    connected["client_info"]["endpoint_id"]
                        .as_str()
                        .context("connection returned no device")?
                        .to_owned(),
                ));
            }
            value => {
                if let Some(peer) = value
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| peers.get(n))
                {
                    return Ok(Some(peer.endpoint_id.clone()));
                }
            }
        }
    }
}

async fn peer(endpoint: &str) -> Result<Option<DiscoveredClientInfo>> {
    let mut cursor = None;
    loop {
        let data = query(CliCommand::Node(NodeCommand::List(page(cursor)))).await?;
        let items: Vec<DiscoveredClientInfo> = serde_json::from_value(data["items"].clone())?;
        if let Some(peer) = items.into_iter().find(|item| item.endpoint_id == endpoint) {
            return Ok(Some(peer));
        }
        cursor = data["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            return Ok(None);
        }
    }
}

fn has_access(peer: &DiscoveredClientInfo, pairing: bool) -> bool {
    let facts = &peer.relationship_view.facts;
    if pairing {
        facts.kinds.contains(&PeerRelationViewKind::BoundDevice)
    } else {
        facts
            .effective_remote_permissions
            .is_some_and(|permissions| permissions.contains(Permissions::LIB_READ_META))
    }
}

fn pairing_comparison(request: &PendingRequestInfo) -> Option<(PairingSessionRef, &PairingComparisonView)> {
    match &request.kind {
        PendingRequestKind::PairingInitiator {
            pairing_session_id,
            comparison,
        }
        | PendingRequestKind::PairingResponder {
            pairing_session_id,
            comparison,
        } => Some((
            PairingSessionRef {
                request_id: request.request_id,
                pairing_session_id: *pairing_session_id,
            },
            comparison,
        )),
        _ => None,
    }
}

async fn pending(
    endpoint: &str,
    pairing: bool,
    exact: Option<PairingSessionRef>,
) -> Result<Option<PendingRequestInfo>> {
    let mut cursor = None;
    loop {
        let data = query(CliCommand::Access(AccessCommand::Pending(page(cursor)))).await?;
        let requests: Vec<PendingRequestInfo> = serde_json::from_value(data["requests"].clone())?;
        if let Some(request) = requests.into_iter().find(|request| {
            if request.endpoint_id != endpoint {
                return false;
            }
            if pairing {
                pairing_comparison(request).is_some_and(|(id, _)| exact.is_none_or(|expected| expected == id))
            } else {
                matches!(request.kind, PendingRequestKind::AccessRequestOutgoing { .. })
            }
        }) {
            return Ok(Some(request));
        }
        cursor = data["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            return Ok(None);
        }
    }
}

async fn relation(terminal: &mut Terminal, ctx: &output::Context, endpoint: &str, pairing: bool) -> Result<()> {
    if peer(endpoint)
        .await?
        .as_ref()
        .is_some_and(|peer| has_access(peer, pairing))
    {
        return Ok(());
    }
    if pairing {
        start_or_resume_pairing(terminal, ctx, endpoint).await?;
        return Ok(());
    }
    let mut request = pending(endpoint, false, None).await?;
    if request.is_none() {
        let command = {
            let relation = loop {
                let value = terminal
                    .ask(
                        "Relationship: 1 Family, 2 Friend, 3 Guest",
                        "关系：1 家人，2 朋友，3 访客",
                        Some("2"),
                    )
                    .await?;
                match value.as_str() {
                    "1" => break "family",
                    "2" => break "friend",
                    "3" => break "guest",
                    _ => {}
                }
            };
            CliCommand::Access(AccessCommand::Request {
                endpoint_id: endpoint.into(),
                role: "library".into(),
                relation: relation.into(),
                message: None,
            })
        };
        query(command).await?;
        request = pending(endpoint, false, None).await?;
    }
    if peer(endpoint)
        .await?
        .as_ref()
        .is_some_and(|peer| has_access(peer, false))
    {
        return Ok(());
    }
    let request = request.context("request is no longer pending; inspect device access")?;
    let result = observe_access(terminal, endpoint, &request).await;
    if result.is_err() {
        writeln!(
            io::stderr(),
            "{}: {}",
            ctx.locale.text("Continue", "继续"),
            ctx.command(["library", "add"])
        )?;
    }
    result
}

/// Returns whether this command observed the exact round finish, rather than an existing binding.
async fn start_or_resume_pairing(terminal: &mut Terminal, ctx: &output::Context, endpoint: &str) -> Result<bool> {
    let current = pending(endpoint, true, None).await?;
    let id = match current.as_ref().and_then(pairing_comparison) {
        Some((id, _)) => id,
        None => {
            let started = query(CliCommand::Pair(PairCommand::Start {
                endpoint_id: endpoint.into(),
            }))
            .await?;
            if started["already_bound"].as_bool() == Some(true) {
                return Ok(false);
            }
            serde_json::from_value(started["session"].clone())?
        }
    };
    run_pairing(terminal, ctx, endpoint, id, false, true).await?;
    Ok(true)
}

async fn observe_access(terminal: &mut Terminal, endpoint: &str, request: &PendingRequestInfo) -> Result<()> {
    writeln!(
        io::stdout(),
        "{} {endpoint}",
        terminal
            .locale
            .text("Approve library access on device", "请在此设备批准曲库访问")
    )?;
    let deadline = tokio::time::sleep(Duration::from_secs(300));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => bail!("{}", terminal.locale.text("Still waiting for the other device.", "仍在等待另一设备。")),
            signal = tokio::signal::ctrl_c() => { signal?; return Err(io::Error::from(io::ErrorKind::Interrupted).into()); }
            result = async {
                if peer(endpoint).await?.as_ref().is_some_and(|peer| has_access(peer, false)) { return Ok(true); }
                let current = pending(endpoint, false, None).await?;
                ensure!(current.as_ref().is_some_and(|current| current.request_id == request.request_id), "{}", terminal.locale.text("The request ended or was replaced; inspect access on the other device.", "请求已结束或被替换，请查看另一设备的访问结果。"));
                tokio::time::sleep(Duration::from_secs(1)).await;
                Ok::<_, anyhow::Error>(false)
            } => if result? { return Ok(()); }
        }
    }
}

pub(super) async fn confirm(ctx: &output::Context, args: &super::PairSessionArgs, no_wait: bool) -> Result<()> {
    let endpoint = PairingTarget::parse_device_id(&args.endpoint_id)?.to_string();
    let id = PairingSessionRef {
        request_id: args.request_id.parse()?,
        pairing_session_id: args.session_id.parse()?,
    };
    run_pairing(&mut Terminal::new(ctx.locale), ctx, &endpoint, id, no_wait, false).await?;
    if !no_wait {
        writeln!(
            io::stdout(),
            "{}",
            ctx.locale.text("Device paired here.", "本机已完成配对。")
        )?;
    }
    Ok(())
}

async fn observe_pairing_read<T>(
    ctx: &output::Context,
    deadline: tokio::time::Instant,
    interrupted: impl Future<Output = io::Result<()>>,
    read: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        signal = interrupted => { signal?; Err(io::Error::from(io::ErrorKind::Interrupted).into()) }
        _ = tokio::time::sleep_until(deadline) => bail!("{}", ctx.locale.text("Still waiting for the other device.", "仍在等待另一设备。")),
        result = read => result,
    }
}

async fn run_pairing(
    terminal: &mut Terminal,
    ctx: &output::Context,
    endpoint: &str,
    id: PairingSessionRef,
    no_wait: bool,
    wait_for_code: bool,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    let request_id = id.request_id.to_string();
    let session_id = id.pairing_session_id.to_string();
    let continue_command = || {
        ctx.command([
            "pair",
            "continue",
            "--endpoint-id",
            endpoint,
            "--request-id",
            &request_id,
            "--session-id",
            &session_id,
        ])
    };
    let mut reported_progress = None;
    loop {
        let status = observe_pairing_read(
            ctx,
            deadline,
            tokio::signal::ctrl_c(),
            query(CliCommand::Pair(PairCommand::Status {
                endpoint_id: endpoint.into(),
                request_id: request_id.clone(),
                session_id: session_id.clone(),
            })),
        )
        .await?;
        let status: Option<PairingStatus> = serde_json::from_value(status["status"].clone())?;
        match status {
            Some(PairingStatus::Bound) => return Ok(()),
            Some(PairingStatus::Failed {
                recovery: PairingRecovery::Retry,
                ..
            }) => {
                bail!(
                    "{}: {}",
                    ctx.locale.text("Continue the same pairing", "继续本轮配对"),
                    continue_command()
                );
            }
            Some(PairingStatus::Failed { .. }) | None => {
                bail!(
                    "{}",
                    ctx.locale
                        .text("This pairing ended or was replaced.", "本轮配对已结束或被替换。")
                );
            }
            Some(PairingStatus::CompareCodes) => {
                if let Some(request) = observe_pairing_read(
                    ctx,
                    deadline,
                    tokio::signal::ctrl_c(),
                    pending(endpoint, true, Some(id)),
                )
                .await?
                    && let Some((_, comparison)) = pairing_comparison(&request)
                    && comparison.status == PairingStatus::CompareCodes
                    && let Some(code) = &comparison.code
                    && !comparison.locally_confirmed
                {
                    let name = match &request.counterparty_display {
                        PendingCounterpartyDisplay::Resolved { display_name, .. } if !display_name.is_empty() => {
                            display_name.as_str()
                        }
                        _ => endpoint.get(..12).unwrap_or(endpoint),
                    };
                    let code = output::pairing_code_for_display(code);
                    writeln!(
                        io::stdout(),
                        "{} {name}: {code}",
                        ctx.locale.text("Compare this code with", "请与此设备比对代码")
                    )?;
                    if !terminal
                        .yes(
                            "Do the two devices show the same code? (y/n)",
                            "两台设备的代码一致吗？(y/n)",
                            None,
                        )
                        .await?
                    {
                        let cancel = ctx.command([
                            "pair",
                            "cancel",
                            "--endpoint-id",
                            endpoint,
                            "--request-id",
                            &request_id,
                            "--session-id",
                            &session_id,
                        ]);
                        writeln!(
                            io::stderr(),
                            "{}: {cancel}",
                            ctx.locale.text("To cancel this pairing", "若要取消本轮配对")
                        )?;
                        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
                    }
                    query(CliCommand::Pair(PairCommand::Confirm {
                        endpoint_id: endpoint.into(),
                        request_id: request_id.clone(),
                        session_id: session_id.clone(),
                    }))
                    .await?;
                    if no_wait {
                        writeln!(
                            io::stdout(),
                            "{}",
                            ctx.locale.text("Confirmed on this device.", "本机已确认。")
                        )?;
                        return Ok(());
                    }
                    continue;
                }
            }
            Some(progress @ (PairingStatus::WaitingForPeer | PairingStatus::Finishing)) => {
                if no_wait {
                    writeln!(
                        io::stdout(),
                        "{}",
                        ctx.locale.text("Confirmed on this device.", "本机已确认。")
                    )?;
                    return Ok(());
                }
                if reported_progress != Some(progress) {
                    reported_progress = Some(progress);
                    writeln!(
                        io::stdout(),
                        "{}",
                        if progress == PairingStatus::Finishing {
                            ctx.locale.text(
                                "Both devices confirmed. Finishing pairing…",
                                "两台设备均已确认，正在完成绑定…",
                            )
                        } else {
                            ctx.locale.text(
                                "Confirmed here. Waiting for the other device.",
                                "本机已确认，等待另一台设备确认。",
                            )
                        }
                    )?;
                    if progress == PairingStatus::WaitingForPeer {
                        writeln!(
                            io::stdout(),
                            "{}: {}",
                            ctx.locale.text(
                                "If the other device already confirmed, continue this pairing",
                                "若对端已确认，可继续本轮配对",
                            ),
                            continue_command(),
                        )?;
                    }
                }
            }
            Some(_) if !wait_for_code => {
                bail!(
                    "{}",
                    ctx.locale
                        .text("The comparison code is not ready yet.", "比对代码尚未准备好。")
                );
            }
            Some(_) => {}
        }
        observe_pairing_read(ctx, deadline, tokio::signal::ctrl_c(), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Ok(())
        })
        .await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn pairing_interrupt_drops_a_pending_observation() {
        let ctx = output::Context::default();
        let (signal, interrupt) = tokio::sync::oneshot::channel();
        let (started, reading) = tokio::sync::oneshot::channel();
        let (release_read, held_read) = tokio::sync::oneshot::channel::<()>();
        let observation = observe_pairing_read(
            &ctx,
            tokio::time::Instant::now() + Duration::from_secs(300),
            async {
                interrupt.await.unwrap();
                Ok(())
            },
            async {
                started.send(()).unwrap();
                held_read.await?;
                Ok(())
            },
        );
        let (result, ()) = tokio::join!(observation, async {
            reading.await.unwrap();
            signal.send(()).unwrap();
        });
        let error = result.unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::Interrupted
        );
        assert!(
            release_read.send(()).is_err(),
            "the read was dropped instead of waiting or cancelling pairing"
        );
    }
}
