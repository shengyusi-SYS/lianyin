use clap::{ArgGroup, Args, Subcommand, ValueEnum};
use lianyin_local_ipc::contract::{CliError, CliErrorCode, CollectionTrack, PlaybackCommand, PlaybackSource};
use lianyin_share::EndpointId;
use lianyin_share::structs::{
    audio_input::{FilePlaybackBehavior, PcmInputFormat},
    music::{MusicId, MusicListEntryId},
    player_state::{PlaybackLoopMode, PlaybackOrderMode},
};

use super::{
    args::{CollectionPageArgs, TrackPageArgs},
    preferences::Locale,
};

#[derive(Debug, Args)]
pub(super) struct PlaybackArgs {
    #[command(subcommand)]
    command: PlaybackSubcommand,
}

#[derive(Debug, Subcommand)]
enum PlaybackSubcommand {
    /// Receive audio from local apps over HTTP.
    Receiver {
        #[arg(long)]
        host: Option<EndpointId>,
        #[arg(value_enum)]
        action: ReceiverCommand,
        #[arg(long)]
        zone: String,
    },
    /// Show the current background and overlay in a region.
    Inputs {
        #[arg(long)]
        zone: String,
    },
    /// Show an audio input's state and result.
    Input {
        #[arg(long)]
        host: Option<EndpointId>,
        id: uuid::Uuid,
        #[arg(long)]
        zone: String,
    },
    /// Stop one audio input.
    StopInput {
        #[arg(long)]
        host: Option<EndpointId>,
        id: uuid::Uuid,
        #[arg(long)]
        zone: String,
    },
    /// Show playback, current selection and region state.
    Status {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// List local and favorited collections.
    Collections(CollectionPageArgs),
    /// Browse collection entries in their original order.
    CollectionTracks {
        collection_id: String,
        #[command(flatten)]
        page: TrackPageArgs,
    },
    #[command(flatten)]
    Control(ControlCommand),
}

#[derive(Debug, Subcommand)]
pub(super) enum ControlCommand {
    /// Play music, a file or PCM from standard input.
    Play(PlayArgs),
    /// Continue playback in the current region.
    Resume {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// Pause playback in the current region.
    Pause {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// Stop playback in the current region.
    Stop {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// Switch between playing and paused, optionally in a specific region.
    Toggle {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// Move to the next track, optionally in a specific region.
    Next {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// Move to the previous track, optionally in a specific region.
    Previous {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// Set the playback position in milliseconds.
    Seek {
        position_ms: u64,
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// Set the Zone volume or adjust one of its outputs.
    Volume {
        #[arg(value_parser = clap::value_parser!(u8).range(0..=100))]
        percent: u8,
        #[arg(long)]
        zone: Option<String>,
        /// Output name or ID.
        #[arg(long, requires = "zone")]
        output: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// Repeat the queue, repeat one track, or play the queue once.
    Loop {
        #[arg(value_enum)]
        mode: LoopMode,
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// Choose sequential or shuffled order.
    Order {
        #[arg(value_enum)]
        mode: OrderMode,
    },
}

#[derive(Debug, Default, Args)]
#[command(group(ArgGroup::new("source").args(["library_id", "collection_id", "queue_id"]).multiple(false)))]
#[command(group(ArgGroup::new("track").args(["music_id", "entry_id"]).multiple(false)))]
#[command(group(ArgGroup::new("selection").args(["music_id", "library_id", "collection_id", "queue_id"]).multiple(true)))]
#[command(group(ArgGroup::new("audio_input").args(["file", "pcm", "url", "resource"]).multiple(false).conflicts_with("selection")))]
pub(super) struct PlayArgs {
    /// Play a local audio file in the specified region.
    #[arg(long, requires = "zone")]
    file: Option<std::path::PathBuf>,
    /// Play an HTTP(S) audio stream or HLS station as the region’s background.
    #[arg(long, requires = "zone", conflicts_with = "behavior")]
    url: Option<String>,
    /// Play a saved source by name or ID.
    #[arg(long)]
    resource: Option<String>,
    /// Use a source shared by this device.
    #[arg(long, requires_all = ["resource", "zone"])]
    from: Option<EndpointId>,
    /// Read interleaved Float32 little-endian PCM from standard input.
    #[arg(long, requires_all = ["zone", "sample_rate", "channels"])]
    pcm: bool,
    #[arg(long, requires = "pcm", value_parser = clap::value_parser!(u32).range(1..))]
    sample_rate: Option<u32>,
    #[arg(long, requires = "pcm", value_parser = clap::value_parser!(u16).range(1..))]
    channels: Option<u16>,
    /// Overlay or replace the background for this input.
    #[arg(long, requires = "audio_input", value_enum)]
    behavior: Option<InputBehavior>,
    #[arg(long)]
    zone: Option<String>,
    #[arg(long, requires = "zone")]
    host: Option<EndpointId>,
    #[arg(long, conflicts_with = "queue_id")]
    music_id: Option<MusicId>,
    /// JSON selection from a local catalog row.
    #[arg(long, requires = "music_id",conflicts_with="collection_id",value_parser=super::music::parse_selection)]
    track_selection: Option<lianyin_share::structs::music::TrackSelection>,
    #[arg(long)]
    library_id: Option<String>,
    #[arg(long)]
    collection_id: Option<String>,
    #[arg(long)]
    queue_id: Option<String>,
    #[arg(long, requires = "source", conflicts_with = "library_id")]
    entry_id: Option<MusicListEntryId>,
    /// Include child libraries.
    #[arg(long, requires = "library_id")]
    include_children: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum InputBehavior {
    Overlay,
    Replace,
}

impl From<InputBehavior> for FilePlaybackBehavior {
    fn from(value: InputBehavior) -> Self {
        match value {
            InputBehavior::Overlay => Self::Overlay,
            InputBehavior::Replace => Self::Replace,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum LoopMode {
    Queue,
    One,
    Once,
}
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum OrderMode {
    Sequential,
    Shuffle,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ReceiverCommand {
    Start,
    Status,
    Stop,
}

impl PlaybackArgs {
    pub(super) fn selection_target(&self) -> (Option<String>, Option<EndpointId>) {
        match &self.command {
            PlaybackSubcommand::Control(command) => command.selection_target(),
            _ => (None, None),
        }
    }
    pub(super) fn into_command(self, locale: Locale) -> Result<PlaybackCommand, CliError> {
        Ok(match self.command {
            PlaybackSubcommand::Receiver { host, zone, action } => {
                use lianyin_share::structs::invoke::ReceiverAction;
                PlaybackCommand::Receiver {
                    host,
                    zone,
                    action: match action {
                        ReceiverCommand::Start => ReceiverAction::Start,
                        ReceiverCommand::Stop => ReceiverAction::Stop,
                        ReceiverCommand::Status => ReceiverAction::Status,
                    },
                }
            }
            PlaybackSubcommand::Inputs { zone } => PlaybackCommand::Inputs { zone },
            PlaybackSubcommand::Input { host, zone, id } => PlaybackCommand::Input { host, zone, id },
            PlaybackSubcommand::StopInput { host, zone, id } => PlaybackCommand::StopInput { host, zone, id },
            PlaybackSubcommand::Status { zone, host } => PlaybackCommand::Status { zone, host },
            PlaybackSubcommand::Collections(page) => PlaybackCommand::Collections(page.into_page()),
            PlaybackSubcommand::CollectionTracks { collection_id, page } => PlaybackCommand::CollectionTracks {
                collection_id,
                offset: page.offset,
                limit: page.limit,
            },
            PlaybackSubcommand::Control(command) => command.into_command(locale)?,
        })
    }

    pub(super) fn needs_selection(&self) -> bool {
        matches!(&self.command, PlaybackSubcommand::Control(command) if command.needs_selection())
    }
}

impl ControlCommand {
    pub(super) fn selection_target(&self) -> (Option<String>, Option<EndpointId>) {
        match self {
            Self::Play(args) => (args.zone.clone(), args.host),
            _ => (None, None),
        }
    }
    pub(super) fn needs_selection(&self) -> bool {
        let Self::Play(args) = self else { return false };
        args.resource.is_none()
            && args.file.is_none()
            && args.url.is_none()
            && !args.pcm
            && args.music_id.is_none()
            && args.library_id.is_none()
            && args.collection_id.is_none()
            && args.queue_id.is_none()
    }

    pub(super) fn into_command(self, locale: Locale) -> Result<PlaybackCommand, CliError> {
        Ok(match self {
            Self::Play(args) => {
                if args.host.is_some() && (args.url.is_some() || args.resource.is_some()) {
                    return Err(CliError::new(
                        CliErrorCode::InvalidArgument,
                        "--host requires a file or PCM input for audio forwarding",
                    ));
                }
                if let Some(resource) = args.resource {
                    return Ok(PlaybackCommand::PlayResource {
                        zone: args.zone,
                        from: args.from,
                        resource,
                        behavior: args.behavior.map(Into::into),
                    });
                }
                if let Some(url) = args.url {
                    return Ok(PlaybackCommand::PlayUrl {
                        zone: args.zone.expect("clap requires a region for audio inputs"),
                        url,
                    });
                }
                if let Some(file) = args.file {
                    let path = std::path::absolute(file)
                        .map_err(|error| CliError::new(CliErrorCode::InvalidArgument, error.to_string()))?;
                    return Ok(PlaybackCommand::PlayFile {
                        host: args.host,
                        zone: args.zone.expect("clap requires a region for audio inputs"),
                        path: path.to_string_lossy().into_owned(),
                        behavior: args.behavior.map(Into::into),
                    });
                }
                if args.pcm {
                    return Ok(PlaybackCommand::OpenPcm {
                        host: args.host,
                        zone: args.zone.expect("clap requires a region for audio inputs"),
                        format: PcmInputFormat {
                            sample_format: Default::default(),
                            layout: None,
                            sample_rate: args.sample_rate.expect("clap requires the PCM sample rate"),
                            channels: args.channels.expect("clap requires the PCM channel count"),
                        },
                        purpose: args
                            .behavior
                            .map(FilePlaybackBehavior::from)
                            .unwrap_or_default()
                            .purpose(),
                    });
                }
                let source = if let Some(library_id) = args.library_id {
                    PlaybackSource::Library {
                        library_id,
                        include_children: args.include_children,
                        music_id: args.music_id,
                    }
                } else if let Some(collection_id) = args.collection_id {
                    PlaybackSource::Collection {
                        collection_id,
                        track: args
                            .entry_id
                            .map(CollectionTrack::Entry)
                            .or_else(|| args.music_id.map(CollectionTrack::Music)),
                    }
                } else if let Some(queue_id) = args.queue_id {
                    PlaybackSource::Queue {
                        queue_id,
                        source_target: None,
                        expected_version: None,
                        entry_id: args.entry_id,
                    }
                } else {
                    PlaybackSource::Music {
                        music_id: args.music_id.ok_or_else(|| {
                            CliError::new(
                                CliErrorCode::InvalidArgument,
                                locale.text("Choose music or a playback source.", "请选择曲目或播放来源。"),
                            )
                        })?,
                    }
                };
                PlaybackCommand::Play {
                    source,
                    selection: args.track_selection,
                    zone: args.zone,
                    host: args.host,
                    guard: None,
                }
            }
            Self::Resume { zone, host } => PlaybackCommand::Resume { zone, host },
            Self::Pause { zone, host } => PlaybackCommand::Pause { zone, host },
            Self::Stop { zone, host } => PlaybackCommand::Stop { zone, host },
            Self::Toggle { zone, host } => PlaybackCommand::Toggle { zone, host },
            Self::Next { zone, host } => PlaybackCommand::Next { zone, host },
            Self::Previous { zone, host } => PlaybackCommand::Previous { zone, host },
            Self::Seek {
                position_ms,
                zone,
                host,
            } => PlaybackCommand::Seek {
                position_ms,
                zone,
                host,
            },
            Self::Volume {
                percent,
                zone,
                output,
                host,
            } => PlaybackCommand::Volume {
                volume: lianyin_share::volume::percent_to_gain(f32::from(percent)),
                zone,
                output,
                host,
            },
            Self::Loop { mode, zone, host } => PlaybackCommand::Loop {
                zone,
                host,
                mode: match mode {
                    LoopMode::Queue => PlaybackLoopMode::RepeatQueue,
                    LoopMode::One => PlaybackLoopMode::RepeatOne,
                    LoopMode::Once => PlaybackLoopMode::OneShotQueue,
                },
            },
            Self::Order { mode } => PlaybackCommand::Order {
                mode: match mode {
                    OrderMode::Sequential => PlaybackOrderMode::Sequential,
                    OrderMode::Shuffle => PlaybackOrderMode::Shuffle,
                },
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn shared_audio_source_cli_selects_the_provider_and_accepts_a_named_grant() {
        let peer = iroh::SecretKey::from_bytes(&[21; 32]).public().to_string();
        let parse = |args: &[&str]| {
            let cli = crate::args::Cli::try_parse_from(args).unwrap();
            serde_json::to_value(crate::args::to_contract(cli.group, Locale::English, false).unwrap()).unwrap()
        };
        let play = parse(&[
            "lianyinctl",
            "play",
            "--resource",
            "Station",
            "--from",
            &peer,
            "--zone",
            "Kitchen",
        ]);
        assert_eq!(play["playback"]["play_resource"]["from"], peer);
        assert_eq!(play["playback"]["play_resource"]["zone"], "Kitchen");
        let grant = parse(&[
            "lianyinctl",
            "access",
            "approve",
            "--request-id",
            "pending",
            "--role",
            "library",
            "--relation",
            "custom",
            "--permissions",
            "audio-source-read",
        ]);
        assert_eq!(
            grant["access"]["approve"]["permissions_bits"],
            lianyin_share::structs::permission::Permissions::AUDIO_SOURCE_READ.bits()
        );
    }

    #[test]
    fn gst_network_input_cli_plays_a_url_in_the_named_zone() {
        let cli = crate::args::Cli::try_parse_from([
            "lianyinctl",
            "play",
            "--url",
            "https://radio.example/live",
            "--zone",
            "客厅",
        ])
        .unwrap();
        let command = crate::args::to_contract(cli.group, Locale::English, false).unwrap();
        let json = serde_json::to_value(command).unwrap();
        assert_eq!(json["playback"]["play_url"]["url"], "https://radio.example/live");
        assert_eq!(json["playback"]["play_url"]["zone"], "客厅");
    }

    #[test]
    fn zone_audio_input_cli_file_and_pcm_keep_explicit_target() {
        let file = crate::args::Cli::try_parse_from([
            "lianyinctl",
            "play",
            "--file",
            "voice.wav",
            "--zone",
            "客厅",
            "--behavior",
            "overlay",
        ])
        .unwrap();
        let command = crate::args::to_contract(file.group, Locale::English, false).unwrap();
        assert!(
            matches!(command, lianyin_local_ipc::contract::CliCommand::Playback(PlaybackCommand::PlayFile {host:None,
            zone, path, behavior: Some(FilePlaybackBehavior::Overlay),
        }) if zone == "客厅" && std::path::Path::new(&path).is_absolute() && path.ends_with("voice.wav"))
        );

        let pcm = crate::args::Cli::try_parse_from([
            "lianyinctl",
            "play",
            "--pcm",
            "--sample-rate",
            "16000",
            "--channels",
            "1",
            "--zone",
            "zone-b",
        ])
        .unwrap();
        let command = crate::args::to_contract(pcm.group, Locale::English, false).unwrap();
        assert_eq!(
            command,
            lianyin_local_ipc::contract::CliCommand::Playback(PlaybackCommand::OpenPcm {
                host: None,
                zone: "zone-b".into(),
                format: PcmInputFormat {
                    sample_format: Default::default(),
                    layout: None,
                    sample_rate: 16000,
                    channels: 1
                },
                purpose: lianyin_share::structs::audio_input::AudioInputPurpose::Overlay,
            })
        );
    }
}
