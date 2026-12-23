use super::{Target, WaitOptions};
use crate::{
    output,
    terminal::{Terminal, query},
};
use anyhow::{Context as _, Result, ensure};
use lianyin_local_ipc::contract::{
    CatalogUpdateSummary, CliCommand, CliResponse, CommercialCommand, LibraryCommand, UpdateChoice, UpdateCommand,
};
use lianyin_share::structs::{catalog_metadata::CatalogUpdateTarget, invoke::LibraryScanSubmission};
use serde_json::Value;
use std::{
    io::{self, Write},
    process::ExitCode,
    time::Duration,
};

/// Bind observation to the receipt from the mutation, never a later status lookup.
pub(crate) fn receipts(command: &CliCommand, data: &Value) -> Result<Vec<(Target, String)>> {
    fn scan(id: &str, value: &Value) -> Result<(Target, String)> {
        Ok(match serde_json::from_value::<LibraryScanSubmission>(value.clone())? {
            LibraryScanSubmission::Local { activity_id } => (Target::LocalScan(id.to_owned()), activity_id),
            LibraryScanSubmission::CatalogUpdate { operation_id } => (
                Target::Update(CatalogUpdateTarget::Library(id.to_owned())),
                operation_id,
            ),
        })
    }
    fn update(value: &Value) -> Result<(Target, String)> {
        Ok((
            Target::Update(serde_json::from_value(value["target"].clone())?),
            value["operation_id"]
                .as_str()
                .context("missing operation receipt")?
                .to_owned(),
        ))
    }
    Ok(match command {
        CliCommand::Library(LibraryCommand::Add { .. }) if !data["scan"].is_null() => vec![scan(
            data["library_id"].as_str().context("missing library receipt")?,
            &data["scan"],
        )?],
        CliCommand::Library(LibraryCommand::Scan { library_id }) => vec![scan(library_id, &data["scan"])?],
        CliCommand::Library(LibraryCommand::ScanAll) => data["submissions"]
            .as_array()
            .context("missing scan receipts")?
            .iter()
            .map(|item| {
                scan(
                    item["library_id"].as_str().context("missing library receipt")?,
                    &item["scan"],
                )
            })
            .collect::<Result<_>>()?,
        CliCommand::Library(LibraryCommand::AddExternal { .. }) if !data["update"].is_null() => {
            vec![update(&data["update"])?]
        }
        CliCommand::Subscription(_) if !data["initial_update"]["Started"].is_null() => {
            vec![update(&data["initial_update"]["Started"])?]
        }
        CliCommand::Update(
            UpdateCommand::Start { .. } | UpdateCommand::Retry { .. } | UpdateCommand::Decide { .. },
        ) => vec![update(data)?],
        CliCommand::Commercial(CommercialCommand::ActivationStart { .. }) => data["operation_id"]
            .as_str()
            .map(|id| vec![(Target::AssistedActivation, id.to_owned())])
            .unwrap_or_default(),
        CliCommand::Library(LibraryCommand::ScanStatus {
            library_id: Some(id), ..
        }) => data["activity"]["activity_id"]
            .as_str()
            .map(|activity| vec![(Target::LocalScan(id.clone()), activity.to_owned())])
            .unwrap_or_default(),
        _ => Vec::new(),
    })
}

pub(crate) async fn observe_submission(
    command: &CliCommand,
    response: &CliResponse,
    ctx: &output::Context,
) -> Result<Option<ExitCode>> {
    if !response.ok {
        return Ok(None);
    }
    let Some(data) = &response.data else {
        return Ok(None);
    };
    let mut targets = receipts(command, data)?;
    // Existing external bindings are idempotent and return no new receipt.
    // Explicit re-entry joins their currently retained update without submitting.
    if targets.is_empty()
        && matches!(command, CliCommand::Library(LibraryCommand::AddExternal { .. }))
        && data["update_start_failed"] == false
    {
        let library_id = data["library_id"].as_str().context("missing saved library")?;
        let target = CatalogUpdateTarget::Library(library_id.to_owned());
        let current = query(CliCommand::Update(UpdateCommand::Status { target: target.clone() })).await?;
        if let Some(id) = current["operation_id"].as_str() {
            targets.push((Target::Update(target), id.to_owned()));
        }
    }
    if targets.is_empty() {
        return Ok(None);
    }
    if let Some(id) = data["library_id"].as_str() {
        writeln!(io::stdout(), "{}: {id}", ctx.locale.text("Library saved", "曲库已保存"))?;
    }
    if let Some(skipped) = data["skipped_busy_root_ids"]
        .as_array()
        .filter(|items| !items.is_empty())
    {
        writeln!(
            io::stdout(),
            "{}: {}",
            ctx.locale.text("Already running", "已在运行"),
            skipped.len()
        )?;
    }
    let mut exit = 0;
    for (target, id) in &targets {
        let timeout = if matches!(target, Target::AssistedActivation) {
            Duration::from_secs(450)
        } else {
            Duration::from_secs(300)
        };
        let result = super::run(
            ctx,
            uuid::Uuid::now_v7().to_string(),
            target.clone(),
            WaitOptions {
                timeout,
                expected_id: Some(id.clone()),
            },
            false,
        )
        .await;
        let result = match finish_review(result, target, ctx, timeout).await {
            Ok(result) => result,
            Err(error) => {
                resume(&targets, ctx)?;
                return Err(error);
            }
        };
        let written = output::write_wait_result(
            &mut io::stdout().lock(),
            &mut io::stderr().lock(),
            &result,
            false,
            &target.command(),
            ctx,
        );
        if written != 0 {
            exit = written;
        }
        if matches!(written, 3 | 130) {
            resume(&targets, ctx)?;
            break;
        }
    }
    Ok(Some(ExitCode::from(exit)))
}

pub(crate) fn resume(targets: &[(Target, String)], ctx: &output::Context) -> Result<()> {
    for (target, id) in targets {
        let words = match target {
            Target::AudioInput { zone, .. } => vec!["playback", "input", id, "--zone", zone],
            Target::LocalScan(library) => vec!["library", "scan-wait", "--library-id", library, "--activity-id", id],
            Target::Update(CatalogUpdateTarget::Library(library)) => {
                vec!["update", "wait", "--library-id", library, "--operation-id", id]
            }
            Target::Update(CatalogUpdateTarget::Musiclist(list)) => {
                vec!["update", "wait", "--musiclist-id", list, "--operation-id", id]
            }
            Target::Update(CatalogUpdateTarget::ZoneExact { .. }) => {
                anyhow::bail!("Zone metadata review is available from Zone details")
            }
            Target::AssistedActivation => vec!["account", "activation", "wait", "--operation-id", id],
        };
        writeln!(
            io::stderr(),
            "{}: {}",
            ctx.locale.text("Resume", "继续查看"),
            ctx.command(words)
        )?;
    }
    Ok(())
}

pub(crate) async fn finish_review(
    mut result: super::WaitResult,
    target: &Target,
    ctx: &output::Context,
    timeout: Duration,
) -> Result<super::WaitResult> {
    let Target::Update(update_target) = target else {
        return Ok(result);
    };
    while result.exit == 4 {
        let id = result.bound_id.clone().context("missing update identity")?;
        let response = review(update_target, &id, ctx).await?;
        if !response.ok {
            return Ok(super::WaitResult {
                bound_id: Some(id),
                exit: crate::response_exit_code(&response),
                response,
            });
        }
        // A decision resumes enumeration; it is not completion of the update.
        result = super::run(
            ctx,
            uuid::Uuid::now_v7().to_string(),
            target.clone(),
            WaitOptions {
                timeout,
                expected_id: Some(id),
            },
            false,
        )
        .await;
    }
    Ok(result)
}

async fn review(target: &CatalogUpdateTarget, id: &str, ctx: &output::Context) -> Result<CliResponse> {
    let mut terminal = Terminal::new(ctx.locale);
    let mut cursor = None;
    loop {
        let command = CliCommand::Update(UpdateCommand::Diff {
            target: target.clone(),
            cursor: cursor.clone(),
            limit: 20,
        });
        let data = query(command.clone()).await?;
        let view: CatalogUpdateSummary = serde_json::from_value(data.clone())?;
        ensure!(
            view.operation_id == id,
            "The update was replaced; inspect the current update before deciding"
        );
        output::write_update_review(&mut io::stdout().lock(), &data, ctx)?;
        let has_more = data["has_more"] == true;
        loop {
            let prompt = if has_more {
                (
                    "n More differences, 1 Use source, 2 Keep local",
                    "n 更多差异，1 使用来源，2 保留本地",
                )
            } else {
                ("1 Use source, 2 Keep local", "1 使用来源，2 保留本地")
            };
            match terminal.ask(prompt.0, prompt.1, None).await?.as_str() {
                "n" if has_more => {
                    cursor = Some(serde_json::from_value(data["next_cursor"].clone())?);
                    break;
                }
                answer @ ("1" | "2") => {
                    return Ok(crate::send_cli_command(
                        uuid::Uuid::now_v7().to_string(),
                        CliCommand::Update(UpdateCommand::Decide {
                            operation_id: id.to_owned(),
                            view_revision: view.revision,
                            choice: if answer == "1" {
                                UpdateChoice::AcceptSource
                            } else {
                                UpdateChoice::KeepLocal
                            },
                        }),
                    )
                    .await);
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cli_library_flow_binds_receipts_without_replacing_them_with_current_status() {
        let local = json!({"library_id":"root", "scan":{"kind":"local","activity_id":"submitted-scan"}});
        for command in [
            CliCommand::Library(LibraryCommand::Add {
                network_mount: false,
                path: "/music".into(),
            }),
            CliCommand::Library(LibraryCommand::Scan {
                library_id: "root".into(),
            }),
        ] {
            let result = receipts(&command, &local).unwrap();
            assert!(
                matches!(&result[..], [(Target::LocalScan(id), activity)] if id == "root" && activity == "submitted-scan")
            );
        }
        let external = json!({"accepted":true,"scan":{"kind":"catalog_update","operation_id":"submitted-update"}});
        let result = receipts(
            &CliCommand::Library(LibraryCommand::Scan {
                library_id: "external".into(),
            }),
            &external,
        )
        .unwrap();
        assert!(
            matches!(&result[..], [(Target::Update(CatalogUpdateTarget::Library(id)), operation)] if id == "external" && operation == "submitted-update")
        );
        let result = receipts(
            &CliCommand::Commercial(CommercialCommand::ActivationStart {
                endpoint_id: "peer".into(),
            }),
            &json!({"operation_id":"activation"}),
        )
        .unwrap();
        assert!(matches!(&result[..], [(Target::AssistedActivation, id)] if id == "activation"));
    }
}
