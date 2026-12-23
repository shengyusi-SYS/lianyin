use anyhow::Result;

use super::{
    args::{Group, PairArgs, PairSubcommand},
    output::Context,
    playback::{ControlCommand, PlayArgs},
    terminal::Terminal,
};

pub(super) async fn shortcut(number: u8, ctx: &Context) -> Result<Option<Group>> {
    let create_region = if crate::LOCAL_PREVIEW { 3 } else { 4 };
    Ok(match number {
        1 => Some(Group::Control(ControlCommand::Play(PlayArgs::default()))),
        2 => Some(Group::Library(super::library::LibraryArgs::guided_add())),
        3 if !crate::LOCAL_PREVIEW => Some(Group::Pair(PairArgs {
            command: PairSubcommand::Start { endpoint_id: None },
        })),
        choice if choice == create_region => {
            let name = Terminal::new(ctx.locale).ask("Region name", "区域名称", None).await?;
            (!name.is_empty()).then(|| Group::Zone(super::zone::ZoneArgs::create(name)))
        }
        _ => None,
    })
}

/// Only guided tasks prepare a host. Explicit commands and queries stay direct.
pub(super) fn needs_host(group: &Option<Group>) -> bool {
    match group {
        Some(Group::Control(command)) => command.needs_selection(),
        Some(Group::Playback(args)) => args.needs_selection(),
        Some(Group::Queue(args)) => args.needs_selection(),
        Some(Group::Output(args)) => args.needs_selection(),
        Some(Group::Zone(args)) => args.needs_host(),
        Some(Group::Library(args)) => args.needs_source_selection(),
        Some(Group::Pair(PairArgs {
            command: PairSubcommand::Start { endpoint_id: None },
        })) => true,
        _ => false,
    }
}
