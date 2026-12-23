//! Region setup keeps the committed region identity through connection steps.
use anyhow::{Context as _, Result, bail};
use lianyin_local_ipc::contract::{CliCommand, CollectionPage, OutputCommand, ZoneCommand};
use lianyin_share::{EndpointId, structs::player_state::AudioDeviceInfoSerializable};
use serde_json::Value;
use std::io::{self, Write};

use super::{
    output::Context,
    terminal::{Pick, Terminal, query},
    zone::{ZoneArgs, ZoneSubcommand},
};

pub(super) async fn run(args: &ZoneArgs, ctx: &Context) -> Result<Option<CliCommand>> {
    let mut terminal = Terminal::new(ctx.locale);
    match &args.command {
        ZoneSubcommand::Select { zone, host } => {
            let Some(zone) = choose_zone(&mut terminal, ctx, zone.as_deref(), *host, false).await? else {
                return Ok(None);
            };
            Ok(Some(CliCommand::Zone(ZoneCommand::Select {
                zone: zone["id"].as_str().context("missing region ID")?.into(),
                host: Some(serde_json::from_value(zone["target"]["host_endpoint_id"].clone())?),
            })))
        }
        ZoneSubcommand::Create { name, .. } => {
            let created = query(CliCommand::Zone(ZoneCommand::Create {
                name: name.clone(),
                device_ids: vec![],
            }))
            .await?;
            let id = created["zone_id"].as_str().context("missing created region ID")?;
            writeln!(
                io::stdout(),
                "{}: {}",
                ctx.locale.text("Created region", "已创建区域"),
                created["name"].as_str().unwrap_or(name)
            )?;
            let result = add_outputs(&mut terminal, ctx, id, true, false).await;
            // Always retain a concrete continuation after creation, including Ctrl-C.
            continuation(ctx, id)?;
            result?;
            Ok(None)
        }
        ZoneSubcommand::AddOutput {
            zone,
            allow_provider_view,
            ..
        } => {
            let Some(region) = choose_zone(&mut terminal, ctx, Some(zone), None, true).await? else {
                return Ok(None);
            };
            let id = region["id"].as_str().context("missing region ID")?;
            let result = add_outputs(&mut terminal, ctx, id, false, *allow_provider_view).await;
            if result.is_err() {
                continuation(ctx, id)?;
            }
            result?;
            Ok(None)
        }
        ZoneSubcommand::RemoveOutput { zone, .. } => {
            let Some(region) = choose_zone(&mut terminal, ctx, Some(zone), None, true).await? else {
                return Ok(None);
            };
            let (devices, viewer) = outputs().await?;
            let members = region["devices"].as_array().context("missing region outputs")?;
            writeln!(
                io::stdout(),
                "{}: {}",
                ctx.locale.text("Remove from", "移出区域"),
                region["name"].as_str().unwrap_or(zone)
            )?;
            let labels = member_labels(members, &devices, viewer, ctx);
            Ok(match terminal.choose(&labels, false, false).await? {
                Pick::Item(index) => Some(CliCommand::Zone(ZoneCommand::RemoveOutput {
                    zone: region["id"].as_str().context("missing region ID")?.into(),
                    device_id: members[index].as_str().context("missing output ID")?.into(),
                })),
                _ => None,
            })
        }
        _ => unreachable!("guided region command"),
    }
}

// Existing output/queue/playback setup remains local until its explicit-target
// contract is adapted. Selection alone consumes the combined navigation list.
pub(super) async fn regions() -> Result<Vec<Value>> {
    Ok(all_regions()
        .await?
        .into_iter()
        .filter(|zone| zone["local"] != false)
        .collect())
}

async fn all_regions() -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut cursor = None;
    loop {
        let data = query(CliCommand::Zone(ZoneCommand::List(CollectionPage {
            cursor,
            limit: 50,
        })))
        .await?;
        items.extend(data["items"].as_array().context("missing regions")?.iter().cloned());
        cursor = data["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            return Ok(items);
        }
    }
}

async fn choose_zone(
    terminal: &mut Terminal,
    ctx: &Context,
    selector: Option<&str>,
    host: Option<EndpointId>,
    local_only: bool,
) -> Result<Option<Value>> {
    let mut zones = if local_only {
        regions().await?
    } else {
        all_regions().await?
    };
    if let Some(host) = host {
        zones.retain(|zone| zone["target"]["host_endpoint_id"] == serde_json::json!(host));
    }
    if let Some(selector) = selector {
        let by_id = zones.iter().any(|zone| zone["id"] == selector);
        zones.retain(|zone| {
            if by_id {
                zone["id"] == selector
            } else {
                zone["name"] == selector
            }
        });
        if zones.len() == 1 {
            return Ok(zones.pop());
        }
        if zones.is_empty() {
            bail!("{}: {selector}", ctx.locale.text("Region not found", "未找到区域"));
        }
    }
    let labels = zones
        .iter()
        .map(|zone| {
            format!(
                "{} · {} · {}",
                zone["name"].as_str().unwrap_or_default(),
                zone["target"]["host_endpoint_id"].as_str().unwrap_or_default(),
                zone["id"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>();
    Ok(match terminal.choose(&labels, false, false).await? {
        Pick::Item(index) => Some(zones.remove(index)),
        _ => None,
    })
}

pub(super) async fn outputs() -> Result<(Vec<AudioDeviceInfoSerializable>, EndpointId)> {
    let mut devices = Vec::new();
    let mut cursor = None;
    loop {
        let data = query(CliCommand::Output(OutputCommand::List(CollectionPage {
            cursor,
            limit: 50,
        })))
        .await?;
        devices.extend(serde_json::from_value::<Vec<AudioDeviceInfoSerializable>>(
            data["items"].clone(),
        )?);
        cursor = data["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            return Ok((devices, serde_json::from_value(data["local_endpoint_id"].clone())?));
        }
    }
}

async fn add_outputs(
    terminal: &mut Terminal,
    ctx: &Context,
    id: &str,
    multiple: bool,
    allow_provider_view: bool,
) -> Result<()> {
    loop {
        let zones = regions().await?;
        let zone = zones
            .iter()
            .find(|zone| zone["id"] == id)
            .context("region no longer exists")?;
        let members = zone["devices"].as_array().context("missing region outputs")?;
        writeln!(
            io::stdout(),
            "{}: {} · {} {}",
            ctx.locale.text("Region", "区域"),
            zone["name"].as_str().unwrap_or(id),
            members.len(),
            ctx.locale.text("outputs", "个输出")
        )?;
        let (mut devices, viewer) = outputs().await?;
        let total = devices.len();
        devices.retain(|device| available_in_region(device, &zones, id, viewer));
        if devices.len() < total {
            writeln!(
                io::stdout(),
                "{}: {}",
                ctx.locale
                    .text("Other outputs are unavailable; check", "其他输出暂不可添加，查看"),
                ctx.command(["output", "list"])
            )?;
        }
        let items = devices
            .iter()
            .map(|device| (device.id.clone(), super::audio_output::label(device, viewer, ctx)))
            .collect::<Vec<_>>();
        let mut labels = super::terminal::distinct_labels(&items, ctx.details);
        if !crate::LOCAL_PREVIEW {
            labels.push(ctx.locale.text("Connect a device", "连接设备").into());
        }
        labels.push(ctx.locale.text("Refresh", "刷新").into());
        let index = match terminal
            .choose_with_exit(&labels, false, false, ctx.locale.text("0 Finish", "0 完成"))
            .await?
        {
            Pick::Item(index) => index,
            _ => return Ok(()),
        };
        if index == devices.len() && !crate::LOCAL_PREVIEW {
            super::connect_flow::pair_with(terminal, ctx, None).await?;
            continue;
        }
        if index >= devices.len() {
            continue;
        }
        let mut device = devices.swap_remove(index);
        if let Some(endpoint) = device.endpoint_id {
            super::connect_flow::output_access(terminal, ctx, &endpoint.to_string()).await?;
            device = outputs()
                .await?
                .0
                .into_iter()
                .find(|current| current.id == device.id)
                .context("output is no longer available")?;
        }
        if !device.enabled
            || device
                .occupancy
                .is_occupied_by_other(device.endpoint_id.unwrap_or(viewer), viewer)
        {
            writeln!(
                io::stdout(),
                "{}",
                ctx.locale.text(
                    "This output is unavailable; choose another or refresh.",
                    "此输出暂不可用，请选择其他输出或刷新。"
                )
            )?;
            continue;
        }
        let add = |allow_provider_view| {
            CliCommand::Zone(ZoneCommand::AddOutput {
                allow_provider_view,
                zone: id.into(),
                device_id: device.id.clone(),
            })
        };
        let mut command = add(allow_provider_view);
        let mut outcome = query(command.clone()).await?;
        if outcome["status"] == "provider_view_consent_required" {
            if !terminal
                .yes(
                    "Allow the client sharing this output to join and view the region? [y/N]",
                    "允许提供音响的客户端加入并查看该区域吗？[y/N]",
                    Some(false),
                )
                .await?
            {
                if multiple {
                    continue;
                }
                return Ok(());
            }
            command = add(true);
            outcome = query(command.clone()).await?;
        }
        let response = lianyin_local_ipc::contract::CliResponse::success(uuid::Uuid::now_v7().to_string(), outcome);
        super::output::write_response(
            &mut io::stdout(),
            &mut io::stderr(),
            &response,
            false,
            Some(&command),
            ctx,
        );
        if !multiple {
            return Ok(());
        }
    }
}

fn available_in_region(
    device: &AudioDeviceInfoSerializable,
    zones: &[Value],
    target: &str,
    viewer: EndpointId,
) -> bool {
    use lianyin_share::structs::player_state::{DEFAULT_DEVICE_ID, DEFAULT_ZONE_ID};
    device.enabled
        && !device
            .occupancy
            .is_occupied_by_other(device.endpoint_id.unwrap_or(viewer), viewer)
        && device.visible_as_zone_candidate()
        && !zones
            .iter()
            .filter(|zone| {
                !(device.id == DEFAULT_DEVICE_ID && zone["id"] == DEFAULT_ZONE_ID && target != DEFAULT_ZONE_ID)
            })
            .any(|zone| {
                zone["devices"]
                    .as_array()
                    .is_some_and(|members| members.iter().any(|id| id.as_str() == Some(&device.id)))
            })
}

fn continuation(ctx: &Context, id: &str) -> Result<()> {
    writeln!(
        io::stdout(),
        "{}: {}",
        ctx.locale.text("Add outputs", "继续添加输出"),
        ctx.command(["zone", "add-output", id])
    )?;
    writeln!(
        io::stdout(),
        "{}: {}",
        ctx.locale.text("Use this region", "使用此区域"),
        ctx.command(["zone", "select", id])
    )?;
    Ok(())
}

fn member_labels(
    members: &[Value],
    devices: &[AudioDeviceInfoSerializable],
    viewer: EndpointId,
    ctx: &Context,
) -> Vec<String> {
    let items = members
        .iter()
        .map(|id| {
            let label = devices
                .iter()
                .find(|device| id.as_str() == Some(&device.id))
                .map(|device| super::audio_output::label(device, viewer, ctx))
                .unwrap_or_else(|| id.as_str().unwrap_or_default().to_owned());
            (id.as_str().unwrap_or_default().to_owned(), label)
        })
        .collect::<Vec<_>>();
    super::terminal::distinct_labels(&items, ctx.details)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cli_ux_add_outputs_excludes_members_of_another_region() {
        let viewer = iroh::SecretKey::generate().public();
        let mut device: AudioDeviceInfoSerializable = serde_json::from_value(json!({
            "id": "speaker-a", "name": "Speaker", "device_type": "local", "sample_rate": null,
            "channels": null, "is_default": false, "status": "Connected", "current_zone_id": "other"
        }))
        .unwrap();
        let zones = [
            json!({"id":"room", "devices":[]}),
            json!({"id":"other", "devices":["speaker-a"]}),
        ];
        assert!(!available_in_region(&device, &zones, "room", viewer));
        device.id = "speaker-b".into();
        assert!(available_in_region(&device, &zones, "room", viewer));
        device.enabled = false;
        assert!(
            !available_in_region(&device, &zones, "room", viewer),
            "disabled outputs cannot be added"
        );
        device.enabled = true;
        device.endpoint_id = Some(iroh::SecretKey::generate().public());
        device.candidate_online = Some(true);
        device.occupancy = lianyin_share::structs::player_state::DeviceOccupancy::OccupiedSelf;
        assert!(
            !available_in_region(&device, &zones, "room", viewer),
            "outputs used by another device cannot be requested"
        );
    }

    #[test]
    fn cli_ux_remove_distinguishes_same_named_outputs() {
        let viewer = iroh::SecretKey::generate().public();
        let devices = ["speaker-a", "speaker-b"].map(|id| {
            serde_json::from_value(json!({
                "id": id, "name": "Speaker", "device_type": "local", "sample_rate": null,
                "channels": null, "is_default": false, "status": "Connected", "current_zone_id": "room"
            }))
            .unwrap()
        });
        let labels = member_labels(
            &[json!("speaker-a"), json!("speaker-b")],
            &devices,
            viewer,
            &Context::default(),
        );
        assert!(labels[0].contains("speaker-a"), "{labels:?}");
        assert!(labels[1].contains("speaker-b"), "{labels:?}");
        let detailed = member_labels(
            &[json!("speaker-a")],
            &devices,
            viewer,
            &Context {
                details: true,
                ..Default::default()
            },
        );
        assert!(detailed[0].contains("speaker-a"), "{detailed:?}");
    }
}
