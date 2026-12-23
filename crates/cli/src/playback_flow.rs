//! Terminal choices reuse the same read and mutation contracts as automation.
use std::io::{self, Write};

use anyhow::Result;
use lianyin_local_ipc::contract::{CliCommand, PlaybackCommand};

use super::{
    output::Context,
    terminal::{Terminal, query},
};

pub(super) async fn play(
    ctx: &Context,
    zone: Option<String>,
    host: Option<lianyin_share::EndpointId>,
) -> Result<Option<CliCommand>> {
    let status = query(CliCommand::Playback(PlaybackCommand::Status { zone, host })).await?;
    writeln!(
        io::stdout(),
        "{}: {}",
        ctx.locale.text("Play in", "播放到"),
        super::output::region_name(&status, ctx)
    )?;
    let target = serde_json::from_value(status["target"].clone())?;
    let guard = serde_json::from_value(status["guard"].clone())?;
    let mut terminal = Terminal::new(ctx.locale);
    Ok(super::content_flow::pick_content(&mut terminal, ctx, true, &target)
        .await?
        .map(|content| {
            CliCommand::Playback(PlaybackCommand::Play {
                source: content.source,
                selection: content.selection,
                zone: None,
                host: None,
                guard: Some(guard),
            })
        }))
}
