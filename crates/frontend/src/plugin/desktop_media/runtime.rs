#[cfg(target_os = "windows")]
use std::io::{BufReader, Cursor, Read};
#[cfg(target_os = "windows")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
#[cfg(any(target_os = "windows", test))]
use std::time::Instant;

use anyhow::{Result, anyhow};
use bevy::prelude::*;
#[cfg(not(target_os = "windows"))]
use lianyin_share::structs::player_state::ZoneId;
use lianyin_share::structs::player_state::{PlaybackState, PlayerState};
#[cfg(not(target_os = "windows"))]
use souvlaki::MediaMetadata;
use souvlaki::{MediaControlEvent, MediaControls, MediaPlayback, MediaPosition, PlatformConfig, SeekDirection};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
#[cfg(target_os = "windows")]
use windows::Storage::Streams::{InMemoryRandomAccessStream, RandomAccessStreamReference};

#[cfg(not(target_os = "windows"))]
use super::session::ActiveSessionKey;
#[cfg(target_os = "windows")]
use super::session::{
    DesktopMediaDesiredSnapshot, MvpDesktopMediaAttemptKey, MvpDesktopMediaSessionKey, cover_path_from_hash,
    file_url_from_path,
};
#[cfg(any(test, not(target_os = "windows")))]
use super::session::{DesktopMediaPlayback, DesktopMediaSnapshot};
use crate::plugin::desktop_wake::{DesktopWakeBus, DesktopWakeBusHandle, DesktopWakeSource};
use crate::plugin::system_media::types::SystemMediaCapabilities;
#[cfg(target_os = "windows")]
use crate::plugin::system_media::{DesktopMediaAcceptedTokenStore, MvpDesktopMediaCommandEnvelope};
use crate::plugin::system_media::{PositionContext, SystemMediaCommand};
use crate::ui::playback_display_clock::PositionContext as PlaybackDisplayPositionContext;

#[cfg(target_os = "windows")]
fn next_platform_publish_generation() -> u64 {
    static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
    NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Debug, Default)]
pub(crate) struct StageRetry {
    dirty: bool,
    attempt: u8,
    next_at: Option<Instant>,
}

#[cfg(any(target_os = "windows", test))]
impl StageRetry {
    #[cfg(target_os = "windows")]
    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn ready(&self, now: Instant) -> bool {
        self.dirty && self.next_at.is_none_or(|deadline| deadline <= now)
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn record_success(&mut self) {
        self.dirty = false;
        self.attempt = 0;
        self.next_at = None;
    }

    pub(crate) fn record_failure(&mut self, now: Instant) -> Duration {
        let delay = match self.attempt {
            0 => Duration::from_secs(1),
            1 => Duration::from_secs(5),
            _ => Duration::from_secs(30),
        };
        self.attempt = self.attempt.saturating_add(1);
        self.dirty = true;
        self.next_at = Some(now + delay);
        delay
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn attempt(&self) -> u8 {
        self.attempt
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn next_at(&self) -> Option<Instant> {
        self.next_at
    }
}

#[cfg(target_os = "windows")]
fn parse_windows_file_url(value: &str) -> Result<PathBuf> {
    let url = url::Url::parse(value).map_err(|_| anyhow!("invalid_file_url"))?;
    if url.scheme() != "file" {
        return Err(anyhow!("invalid_file_url"));
    }
    url.to_file_path().map_err(|_| anyhow!("invalid_file_url"))
}

#[cfg(target_os = "windows")]
fn validate_windows_artwork_path(value: &str, probe: impl FnOnce(&Path) -> std::io::Result<()>) -> Result<PathBuf> {
    let path = parse_windows_file_url(value)?;
    probe(&path).map_err(|error| anyhow!(windows_artwork_io_category(error.kind())))?;
    Ok(path)
}

#[cfg(target_os = "windows")]
fn windows_artwork_io_category(kind: std::io::ErrorKind) -> &'static str {
    match kind {
        std::io::ErrorKind::NotFound => "artwork_missing",
        std::io::ErrorKind::PermissionDenied => "artwork_access_denied",
        _ => "platform_artwork_failed",
    }
}

#[cfg(target_os = "windows")]
fn windows_artwork_hresult_category(code: windows::core::HRESULT) -> &'static str {
    use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    use windows::core::HRESULT;

    if code == E_ACCESSDENIED || code == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) {
        "artwork_access_denied"
    } else if code == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0) || code == HRESULT::from_win32(ERROR_PATH_NOT_FOUND.0)
    {
        "artwork_missing"
    } else {
        "platform_artwork_failed"
    }
}

#[cfg(target_os = "windows")]
fn stable_windows_artwork_error(error: windows::core::Error) -> anyhow::Error {
    anyhow!(windows_artwork_hresult_category(error.code()))
}

#[cfg(target_os = "windows")]
const WINDOWS_ARTWORK_MAX_BYTES: usize = 8 * 1024 * 1024;
#[cfg(target_os = "windows")]
const WINDOWS_ARTWORK_MAX_DIMENSION: u32 = 1024;
#[cfg(target_os = "windows")]
const WINDOWS_ARTWORK_MAX_DECODED_BYTES: u64 = 4 * 1024 * 1024;

#[cfg(target_os = "windows")]
fn transcode_windows_artwork_to_png(input: &[u8]) -> Result<Vec<u8>> {
    use image::{DynamicImage, ImageDecoder, ImageFormat, codecs::webp::WebPDecoder};

    if input.len() > WINDOWS_ARTWORK_MAX_BYTES {
        return Err(anyhow!("artwork_too_large"));
    }

    let decoder = WebPDecoder::new(BufReader::new(Cursor::new(input))).map_err(|_| anyhow!("artwork_decode_failed"))?;
    validate_windows_artwork_is_static(decoder.has_animation())?;
    let (width, height) = decoder.dimensions();
    if width > WINDOWS_ARTWORK_MAX_DIMENSION
        || height > WINDOWS_ARTWORK_MAX_DIMENSION
        || decoder.total_bytes() > WINDOWS_ARTWORK_MAX_DECODED_BYTES
    {
        return Err(anyhow!("artwork_too_large"));
    }
    let image = DynamicImage::from_decoder(decoder).map_err(|_| anyhow!("artwork_decode_failed"))?;
    let mut png = Cursor::new(Vec::new());
    image
        .write_to(&mut png, ImageFormat::Png)
        .map_err(|_| anyhow!("platform_artwork_failed"))?;
    Ok(png.into_inner())
}

#[cfg(target_os = "windows")]
fn validate_windows_artwork_is_static(is_animated: bool) -> Result<()> {
    if is_animated {
        Err(anyhow!("artwork_decode_failed"))
    } else {
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn write_windows_artwork_png_stream(png: &[u8]) -> Result<(InMemoryRandomAccessStream, RandomAccessStreamReference)> {
    use windows::Storage::Streams::DataWriter;

    let expected = u32::try_from(png.len()).map_err(|_| anyhow!("platform_artwork_failed"))?;
    let stream = InMemoryRandomAccessStream::new().map_err(stable_windows_artwork_error)?;
    let output = stream.GetOutputStreamAt(0).map_err(stable_windows_artwork_error)?;
    let writer = DataWriter::CreateDataWriter(&output).map_err(stable_windows_artwork_error)?;
    writer.WriteBytes(png).map_err(stable_windows_artwork_error)?;
    let stored = writer
        .StoreAsync()
        .map_err(stable_windows_artwork_error)?
        .join()
        .map_err(stable_windows_artwork_error)?;
    if stored != expected {
        return Err(anyhow!("platform_artwork_failed"));
    }
    let _output = writer.DetachStream().map_err(stable_windows_artwork_error)?;
    writer.Close().map_err(stable_windows_artwork_error)?;
    stream.Seek(0).map_err(stable_windows_artwork_error)?;
    let reference = RandomAccessStreamReference::CreateFromStream(&stream).map_err(stable_windows_artwork_error)?;
    Ok((stream, reference))
}

#[cfg(target_os = "windows")]
#[derive(Debug, PartialEq, Eq)]
enum WindowsPendingArtwork<L> {
    Set(L),
    Clear,
}

#[cfg(target_os = "windows")]
#[derive(Debug, PartialEq, Eq)]
struct WindowsArtworkLeaseState<L> {
    committed: Option<L>,
    pending: Option<WindowsPendingArtwork<L>>,
}

#[cfg(target_os = "windows")]
impl<L> WindowsArtworkLeaseState<L> {
    fn new(committed: Option<L>) -> Self {
        Self {
            committed,
            pending: None,
        }
    }

    #[cfg(test)]
    fn committed(&self) -> Option<&L> {
        self.committed.as_ref()
    }

    #[cfg(test)]
    fn pending(&self) -> Option<&WindowsPendingArtwork<L>> {
        self.pending.as_ref()
    }

    fn stage_set(&mut self, lease: L) {
        self.pending = Some(WindowsPendingArtwork::Set(lease));
    }

    fn stage_clear(&mut self) {
        self.pending = Some(WindowsPendingArtwork::Clear);
    }

    fn reusable(&self, mut same_key: impl FnMut(&L) -> bool) -> Option<&L> {
        if let Some(WindowsPendingArtwork::Set(lease)) = self.pending.as_ref() {
            if same_key(lease) {
                return Some(lease);
            }
        }
        let committed = self.committed.as_ref()?;
        same_key(committed).then_some(committed)
    }

    fn needs_commit_before_new(&self) -> bool {
        self.committed.is_some() && matches!(self.pending, Some(WindowsPendingArtwork::Set(_)))
    }

    fn commit(&mut self) {
        match self.pending.take() {
            Some(WindowsPendingArtwork::Set(lease)) => self.committed = Some(lease),
            Some(WindowsPendingArtwork::Clear) => self.committed = None,
            None => {}
        }
    }
}

#[cfg(target_os = "windows")]
#[derive(Clone)]
struct WindowsArtworkLease {
    key: PathBuf,
    _stream: InMemoryRandomAccessStream,
    reference: RandomAccessStreamReference,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopMediaBaseMetadata {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopMediaPlaybackFields {
    pub playback_state: PlaybackState,
    pub progress_held: bool,
    pub position_ms: Option<u64>,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DesktopMediaPublishStage {
    Base,
    Playback,
    Artwork,
    Clear,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DesktopMediaRetryStage {
    Publish(DesktopMediaPublishStage),
    #[allow(dead_code)]
    FullRead,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DesktopMediaRetryDeadline {
    pub(crate) owner_generation: u64,
    pub(crate) stage: DesktopMediaRetryStage,
    pub(crate) attempt: u8,
    pub(crate) next_at: Instant,
    #[cfg(target_os = "windows")]
    pub(crate) attempt_key: Option<MvpDesktopMediaAttemptKey>,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
struct DesktopMediaBaseAppliedKey {
    session_key: MvpDesktopMediaSessionKey,
    metadata: DesktopMediaBaseMetadata,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
struct DesktopMediaPlaybackAppliedKey {
    session_key: MvpDesktopMediaSessionKey,
    playback: DesktopMediaPlaybackFields,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
struct ArtworkRequestKey {
    session_key: MvpDesktopMediaSessionKey,
    cover_key: String,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopMediaPublicationState {
    Empty,
    Publishing,
    Published,
    Clearing,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WindowsSmtcOwnedState {
    base: Option<DesktopMediaBaseMetadata>,
    playback: Option<DesktopMediaPlaybackFields>,
    artwork: Option<PathBuf>,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
enum WindowsSmtcOperation {
    SetBase(DesktopMediaBaseMetadata),
    SetPlayback(PlaybackState),
    SetPlaybackTypeMusic,
    SetTimeline {
        duration_ms: Option<u64>,
        position_ms: Option<u64>,
    },
    SetArtwork(PathBuf),
    ClearAll,
    CommitDisplay,
}

#[cfg(target_os = "windows")]
fn windows_smtc_update_plan(
    stage: DesktopMediaPublishStage,
    state: &WindowsSmtcOwnedState,
) -> Vec<WindowsSmtcOperation> {
    let timeline = || WindowsSmtcOperation::SetTimeline {
        duration_ms: state.base.as_ref().and_then(|base| base.duration_ms),
        position_ms: state.playback.as_ref().and_then(|playback| playback.position_ms),
    };

    match stage {
        DesktopMediaPublishStage::Base => {
            let Some(base) = state.base.clone() else {
                return Vec::new();
            };
            vec![
                WindowsSmtcOperation::SetBase(base),
                WindowsSmtcOperation::SetPlaybackTypeMusic,
                timeline(),
                WindowsSmtcOperation::CommitDisplay,
            ]
        }
        DesktopMediaPublishStage::Playback => {
            let Some(playback) = state.playback.as_ref() else {
                return Vec::new();
            };
            vec![
                WindowsSmtcOperation::SetPlayback(
                    if playback.playback_state == PlaybackState::Playing && playback.progress_held {
                        PlaybackState::Buffering
                    } else {
                        playback.playback_state
                    },
                ),
                timeline(),
            ]
        }
        DesktopMediaPublishStage::Artwork => {
            let mut operations = state
                .artwork
                .clone()
                .map(WindowsSmtcOperation::SetArtwork)
                .into_iter()
                .collect::<Vec<_>>();
            operations.push(WindowsSmtcOperation::CommitDisplay);
            operations
        }
        DesktopMediaPublishStage::Clear => vec![
            WindowsSmtcOperation::SetPlayback(PlaybackState::Stopped),
            WindowsSmtcOperation::ClearAll,
            WindowsSmtcOperation::SetPlaybackTypeMusic,
            WindowsSmtcOperation::SetTimeline {
                duration_ms: Some(0),
                position_ms: Some(0),
            },
            WindowsSmtcOperation::CommitDisplay,
        ],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopMediaControlState {
    PendingWindowHandle,
    Ready,
    Disabled,
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopMediaFullReadFailure {
    Transport,
}

#[cfg(not(target_os = "windows"))]
type DesktopMediaControlIdentity = (
    lianyin_share::structs::invoke::PlaybackAuthorityGuard,
    Option<lianyin_share::structs::zone_control::ZoneEntryIntent>,
);
#[cfg(not(target_os = "windows"))]
type DesktopMediaControlStore = std::sync::Arc<std::sync::RwLock<Option<DesktopMediaControlIdentity>>>;
#[derive(Debug, Clone)]
pub enum DesktopMediaRawEvent {
    Platform(MediaControlEvent),
    #[cfg(not(target_os = "windows"))]
    Captured {
        event: MediaControlEvent,
        identity: DesktopMediaControlIdentity,
    },
    #[cfg(target_os = "windows")]
    Guarded(MvpDesktopMediaCommandEnvelope),
    #[cfg(target_os = "windows")]
    RetryDeadline(DesktopMediaRetryDeadline),
    #[cfg(not(target_os = "windows"))]
    BootstrapResolved {
        key: ActiveSessionKey,
        resolved_zone_id: Option<ZoneId>,
        state: Option<PlayerState>,
    },
    #[cfg(target_os = "windows")]
    BootstrapResolved {
        key: MvpDesktopMediaAttemptKey,
        result: std::result::Result<PlayerState, DesktopMediaFullReadFailure>,
    },
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopMediaDispatchMode {
    // Windows production is guarded; the legacy variant remains the unchanged non-Windows path.
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    Legacy,
    #[cfg(target_os = "windows")]
    Guarded,
}

#[cfg(target_os = "windows")]
pub(crate) const fn desktop_media_production_dispatch_mode() -> DesktopMediaDispatchMode {
    #[cfg(target_os = "windows")]
    {
        DesktopMediaDispatchMode::Guarded
    }
    #[cfg(not(target_os = "windows"))]
    {
        DesktopMediaDispatchMode::Legacy
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventMapping {
    Dispatch(SystemMediaCommand),
    Ignored,
}

#[derive(Clone)]
pub struct DesktopMediaEventBridge {
    #[cfg(not(target_os = "windows"))]
    control_store: Option<DesktopMediaControlStore>,
    tx: UnboundedSender<DesktopMediaRawEvent>,
    wake: Option<DesktopWakeBusHandle>,
    #[cfg(target_os = "windows")]
    dispatch_mode: DesktopMediaDispatchMode,
    #[cfg(target_os = "windows")]
    accepted_tokens: DesktopMediaAcceptedTokenStore,
}

impl DesktopMediaEventBridge {
    #[cfg(any(test, not(target_os = "windows")))]
    pub fn new(tx: UnboundedSender<DesktopMediaRawEvent>, wake: Option<DesktopWakeBusHandle>) -> Self {
        Self {
            tx,
            wake,
            #[cfg(not(target_os = "windows"))]
            control_store: None,
            #[cfg(target_os = "windows")]
            dispatch_mode: DesktopMediaDispatchMode::Legacy,
            #[cfg(target_os = "windows")]
            accepted_tokens: DesktopMediaAcceptedTokenStore::default(),
        }
    }

    #[cfg(target_os = "windows")]
    pub fn new_with_dispatch_mode(
        tx: UnboundedSender<DesktopMediaRawEvent>,
        wake: Option<DesktopWakeBusHandle>,
        dispatch_mode: DesktopMediaDispatchMode,
        accepted_tokens: DesktopMediaAcceptedTokenStore,
    ) -> Self {
        Self {
            tx,
            wake,
            #[cfg(not(target_os = "windows"))]
            control_store: None,
            dispatch_mode,
            accepted_tokens,
        }
    }

    pub fn handle(&self, event: MediaControlEvent) {
        #[cfg(target_os = "windows")]
        let raw_event = match self.dispatch_mode {
            DesktopMediaDispatchMode::Legacy => Some(DesktopMediaRawEvent::Platform(event)),
            DesktopMediaDispatchMode::Guarded => match map_media_control_event(event, None) {
                EventMapping::Dispatch(command) => {
                    self.accepted_tokens.capture(command).map(DesktopMediaRawEvent::Guarded)
                }
                EventMapping::Ignored => None,
            },
        };
        #[cfg(not(target_os = "windows"))]
        let raw_event = match self.control_store.as_ref() {
            Some(store) => store
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
                .map(|identity| DesktopMediaRawEvent::Captured { event, identity }),
            None => Some(DesktopMediaRawEvent::Platform(event)),
        };
        let Some(raw_event) = raw_event else {
            return;
        };
        #[cfg(target_os = "windows")]
        if let DesktopMediaRawEvent::Guarded(envelope) = &raw_event {
            tracing::info!(command_id = %envelope.command_id, "command_captured");
        }
        match self.tx.send(raw_event) {
            Ok(()) => {
                if let Some(wake) = &self.wake {
                    wake.request_wake(DesktopWakeSource::DesktopMediaEvent);
                }
            }
            Err(error) => {
                tracing::warn!(
                    reason = %error,
                    "desktop_media: failed to enqueue platform media event"
                );
            }
        }
    }
}

#[cfg(target_os = "windows")]
trait MediaControlSink {
    fn set_capabilities(&mut self, capabilities: SystemMediaCapabilities) -> Result<()>;
    fn replace_base_metadata(&mut self, metadata: &DesktopMediaBaseMetadata) -> Result<()>;
    fn set_artwork(&mut self, artwork: Option<&str>) -> Result<()>;
    fn set_playback(&mut self, playback: DesktopMediaPlaybackFields) -> Result<()>;
    fn clear_all(&mut self) -> Result<()>;
    fn detach(&mut self) -> Result<()>;
}

#[cfg(not(target_os = "windows"))]
trait MediaControlSink {
    fn set_capabilities(&mut self, capabilities: SystemMediaCapabilities) -> Result<()>;
    fn set_playback(&mut self, playback: MediaPlayback) -> Result<()>;
    fn set_metadata(&mut self, metadata: MediaMetadata<'_>) -> Result<()>;
    fn clear(&mut self) -> Result<()>;
    fn detach(&mut self) -> Result<()>;
}

fn platform_capabilities(value: SystemMediaCapabilities) -> souvlaki::MediaCapabilities {
    souvlaki::MediaCapabilities {
        play: value.play,
        pause: value.pause,
        stop: value.stop,
        next: value.next,
        previous: value.previous,
        seek: value.seek,
    }
}

struct SouvlakiSink {
    controls: MediaControls,
}

impl SouvlakiSink {
    fn new(config: PlatformConfig<'static>, bridge: DesktopMediaEventBridge) -> Result<Self> {
        let mut controls = MediaControls::new(config)?;
        controls.attach(move |event| bridge.handle(event))?;
        controls.set_capabilities(platform_capabilities(SystemMediaCapabilities::default()))?;
        Ok(Self { controls })
    }
}

#[cfg(not(target_os = "windows"))]
impl MediaControlSink for SouvlakiSink {
    fn set_capabilities(&mut self, capabilities: SystemMediaCapabilities) -> Result<()> {
        self.controls.set_capabilities(platform_capabilities(capabilities))?;
        Ok(())
    }

    fn set_playback(&mut self, playback: MediaPlayback) -> Result<()> {
        self.controls.set_playback(playback)?;
        Ok(())
    }

    fn set_metadata(&mut self, metadata: MediaMetadata<'_>) -> Result<()> {
        self.controls.set_metadata(metadata)?;
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        self.controls.set_playback(MediaPlayback::Stopped)?;
        self.controls.set_metadata(MediaMetadata::default())?;
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        self.controls.detach()?;
        Ok(())
    }
}

#[cfg(target_os = "windows")]
struct WindowsMediaSink {
    callback_controls: SouvlakiSink,
    controls: windows::Media::SystemMediaTransportControls,
    display_updater: windows::Media::SystemMediaTransportControlsDisplayUpdater,
    timeline_properties: windows::Media::SystemMediaTransportControlsTimelineProperties,
    owned_state: WindowsSmtcOwnedState,
    artwork_leases: WindowsArtworkLeaseState<WindowsArtworkLease>,
}

#[cfg(target_os = "windows")]
impl WindowsMediaSink {
    fn new(config: PlatformConfig<'static>, bridge: DesktopMediaEventBridge) -> Result<Self> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;

        let hwnd = config.hwnd.ok_or_else(|| anyhow!("missing_window_handle"))?;
        let callback_controls = SouvlakiSink::new(config, bridge)?;
        let interop: ISystemMediaTransportControlsInterop = windows::core::factory::<
            windows::Media::SystemMediaTransportControls,
            ISystemMediaTransportControlsInterop,
        >()?;
        let controls: windows::Media::SystemMediaTransportControls = unsafe { interop.GetForWindow(HWND(hwnd)) }?;
        let display_updater = controls.DisplayUpdater()?;
        let timeline_properties = windows::Media::SystemMediaTransportControlsTimelineProperties::new()?;
        Ok(Self {
            callback_controls,
            controls,
            display_updater,
            timeline_properties,
            owned_state: WindowsSmtcOwnedState::default(),
            artwork_leases: WindowsArtworkLeaseState::new(None),
        })
    }

    fn execute(&mut self, operation: WindowsSmtcOperation) -> Result<()> {
        use windows::Foundation::TimeSpan;
        use windows::Media::{MediaPlaybackStatus, MediaPlaybackType};
        use windows::core::HSTRING;

        match operation {
            WindowsSmtcOperation::SetBase(metadata) => {
                let properties = self.display_updater.MusicProperties()?;
                properties.SetTitle(&HSTRING::from(metadata.title))?;
                properties.SetArtist(&HSTRING::from(metadata.artist))?;
                properties.SetAlbumTitle(&HSTRING::from(metadata.album.unwrap_or_default()))?;
            }
            WindowsSmtcOperation::SetPlayback(playback) => {
                let status = match playback {
                    PlaybackState::Playing => MediaPlaybackStatus::Playing,
                    PlaybackState::Buffering => MediaPlaybackStatus::Changing,
                    PlaybackState::Paused | PlaybackState::Pausing | PlaybackState::Error => {
                        MediaPlaybackStatus::Paused
                    }
                    PlaybackState::Stopped => MediaPlaybackStatus::Stopped,
                };
                self.controls.SetPlaybackStatus(status)?;
            }
            WindowsSmtcOperation::SetPlaybackTypeMusic => {
                self.display_updater.SetType(MediaPlaybackType::Music)?;
            }
            WindowsSmtcOperation::SetTimeline {
                duration_ms,
                position_ms,
            } => {
                let duration = Duration::from_millis(duration_ms.unwrap_or_default());
                self.timeline_properties.SetStartTime(TimeSpan::default())?;
                self.timeline_properties.SetMinSeekTime(TimeSpan::default())?;
                self.timeline_properties.SetEndTime(TimeSpan::from(duration))?;
                self.timeline_properties.SetMaxSeekTime(TimeSpan::from(duration))?;
                self.timeline_properties
                    .SetPosition(TimeSpan::from(Duration::from_millis(position_ms.unwrap_or_default())))?;
                self.controls.UpdateTimelineProperties(&self.timeline_properties)?;
            }
            WindowsSmtcOperation::SetArtwork(path) => {
                let lease = if let Some(pending) = self.artwork_leases.reusable(|lease| lease.key == path).cloned() {
                    pending
                } else {
                    if self.artwork_leases.needs_commit_before_new() {
                        self.display_updater.Update().map_err(stable_windows_artwork_error)?;
                        self.artwork_leases.commit();
                    }
                    let file = std::fs::File::open(&path)
                        .map_err(|error| anyhow!(windows_artwork_io_category(error.kind())))?;
                    let mut input = Vec::new();
                    file.take((WINDOWS_ARTWORK_MAX_BYTES + 1) as u64)
                        .read_to_end(&mut input)
                        .map_err(|error| anyhow!(windows_artwork_io_category(error.kind())))?;
                    let png = transcode_windows_artwork_to_png(&input)?;
                    let (stream, reference) = write_windows_artwork_png_stream(&png)?;
                    WindowsArtworkLease {
                        key: path,
                        _stream: stream,
                        reference,
                    }
                };
                self.display_updater
                    .SetThumbnail(&lease.reference)
                    .map_err(stable_windows_artwork_error)?;
                self.artwork_leases.stage_set(lease);
            }
            WindowsSmtcOperation::ClearAll => {
                self.display_updater.ClearAll().map_err(stable_windows_artwork_error)?;
                self.artwork_leases.stage_clear();
                let none: Option<&RandomAccessStreamReference> = None;
                self.display_updater
                    .SetThumbnail(none)
                    .map_err(stable_windows_artwork_error)?;
            }
            WindowsSmtcOperation::CommitDisplay => {
                self.display_updater.Update().map_err(stable_windows_artwork_error)?;
                self.artwork_leases.commit();
            }
        }
        Ok(())
    }

    fn execute_stage(&mut self, stage: DesktopMediaPublishStage) -> Result<()> {
        for operation in windows_smtc_update_plan(stage, &self.owned_state) {
            self.execute(operation)?;
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl MediaControlSink for WindowsMediaSink {
    fn set_capabilities(&mut self, capabilities: SystemMediaCapabilities) -> Result<()> {
        self.controls.SetIsPlayEnabled(capabilities.play)?;
        self.controls.SetIsPauseEnabled(capabilities.pause)?;
        self.controls.SetIsStopEnabled(capabilities.stop)?;
        self.controls.SetIsNextEnabled(capabilities.next)?;
        self.controls.SetIsPreviousEnabled(capabilities.previous)?;
        self.controls.SetIsFastForwardEnabled(capabilities.seek)?;
        self.controls.SetIsRewindEnabled(capabilities.seek)?;
        // SMTC has no independent timeline-seek enabled property. The existing
        // application callback and host still check Seek before adoption.
        Ok(())
    }

    fn replace_base_metadata(&mut self, metadata: &DesktopMediaBaseMetadata) -> Result<()> {
        self.owned_state.base = Some(metadata.clone());
        self.execute_stage(DesktopMediaPublishStage::Base)
    }

    fn set_artwork(&mut self, artwork: Option<&str>) -> Result<()> {
        self.owned_state.artwork = match artwork {
            Some(value) => Some(validate_windows_artwork_path(value, |path| {
                std::fs::File::open(path).map(|_| ())
            })?),
            None => {
                let none: Option<&RandomAccessStreamReference> = None;
                self.display_updater
                    .SetThumbnail(none)
                    .map_err(stable_windows_artwork_error)?;
                self.artwork_leases.stage_clear();
                None
            }
        };
        self.execute_stage(DesktopMediaPublishStage::Artwork)
    }

    fn set_playback(&mut self, playback: DesktopMediaPlaybackFields) -> Result<()> {
        self.owned_state.playback = Some(playback);
        self.execute_stage(DesktopMediaPublishStage::Playback)
    }

    fn clear_all(&mut self) -> Result<()> {
        self.execute_stage(DesktopMediaPublishStage::Clear)?;
        self.owned_state = WindowsSmtcOwnedState::default();
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        self.callback_controls.controls.detach()?;
        Ok(())
    }
}

pub(crate) struct DesktopMediaRuntime {
    state: DesktopMediaControlState,
    sink: Option<Box<dyn MediaControlSink>>,
    event_tx: UnboundedSender<DesktopMediaRawEvent>,
    event_rx: UnboundedReceiver<DesktopMediaRawEvent>,
    wake_handle: Option<DesktopWakeBusHandle>,
    #[cfg(not(target_os = "windows"))]
    last_metadata_key: Option<DesktopMediaMetadataPublishKey>,
    #[cfg(not(target_os = "windows"))]
    last_playback_key: Option<DesktopMediaPlaybackPublishKey>,
    #[cfg(target_os = "windows")]
    desired_session_key: Option<MvpDesktopMediaSessionKey>,
    #[cfg(target_os = "windows")]
    base_applied_key: Option<DesktopMediaBaseAppliedKey>,
    #[cfg(target_os = "windows")]
    playback_applied_key: Option<DesktopMediaPlaybackAppliedKey>,
    #[cfg(target_os = "windows")]
    artwork_applied_key: Option<ArtworkRequestKey>,
    #[cfg(target_os = "windows")]
    suppressed_artwork_key: Option<ArtworkRequestKey>,
    #[cfg(target_os = "windows")]
    base_retry: StageRetry,
    #[cfg(target_os = "windows")]
    playback_retry: StageRetry,
    #[cfg(target_os = "windows")]
    artwork_retry: StageRetry,
    #[cfg(target_os = "windows")]
    clear_retry: StageRetry,
    #[cfg(target_os = "windows")]
    base_scheduled_deadline: Option<DesktopMediaRetryDeadline>,
    #[cfg(target_os = "windows")]
    playback_scheduled_deadline: Option<DesktopMediaRetryDeadline>,
    #[cfg(target_os = "windows")]
    artwork_scheduled_deadline: Option<DesktopMediaRetryDeadline>,
    #[cfg(target_os = "windows")]
    clear_scheduled_deadline: Option<DesktopMediaRetryDeadline>,
    #[cfg(target_os = "windows")]
    retry_deadlines_to_schedule: Vec<DesktopMediaRetryDeadline>,
    #[cfg(target_os = "windows")]
    platform_publish_generation: u64,
    #[cfg(target_os = "windows")]
    publication_state: DesktopMediaPublicationState,
    #[cfg(target_os = "windows")]
    initial_clear_done: bool,
    #[cfg(not(target_os = "windows"))]
    last_snapshot: Option<DesktopMediaSnapshot>,
    #[cfg(target_os = "windows")]
    last_desired_snapshot: Option<DesktopMediaDesiredSnapshot>,
    #[cfg(target_os = "windows")]
    accepted_tokens: DesktopMediaAcceptedTokenStore,
    #[cfg(target_os = "windows")]
    commands_enabled: bool,
    #[cfg(not(target_os = "windows"))]
    control_store: DesktopMediaControlStore,
    init_error: Option<String>,
    applied_capabilities: Option<SystemMediaCapabilities>,
}

impl DesktopMediaRuntime {
    pub(crate) fn set_capabilities(&mut self, capabilities: SystemMediaCapabilities) -> Result<()> {
        if self.applied_capabilities == Some(capabilities) {
            return Ok(());
        }
        // Native setters may partially succeed. Never retain an old success
        // marker after failure; a later projection event must retry the value.
        self.applied_capabilities = None;
        self.sink
            .as_mut()
            .ok_or_else(|| anyhow!("desktop media runtime has no active sink"))?
            .set_capabilities(capabilities)?;
        self.applied_capabilities = Some(capabilities);
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn pending_window_handle() -> Self {
        Self::pending_window_handle_with_wake(None)
    }

    pub(crate) fn pending_window_handle_with_wake(wake_handle: Option<DesktopWakeBusHandle>) -> Self {
        let (event_tx, event_rx) = unbounded_channel();
        Self {
            state: DesktopMediaControlState::PendingWindowHandle,
            sink: None,
            event_tx,
            event_rx,
            wake_handle,
            #[cfg(not(target_os = "windows"))]
            last_metadata_key: None,
            #[cfg(not(target_os = "windows"))]
            last_playback_key: None,
            #[cfg(target_os = "windows")]
            desired_session_key: None,
            #[cfg(target_os = "windows")]
            base_applied_key: None,
            #[cfg(target_os = "windows")]
            playback_applied_key: None,
            #[cfg(target_os = "windows")]
            artwork_applied_key: None,
            #[cfg(target_os = "windows")]
            suppressed_artwork_key: None,
            #[cfg(target_os = "windows")]
            base_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            playback_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            artwork_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            clear_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            base_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            playback_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            artwork_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            clear_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            retry_deadlines_to_schedule: Vec::new(),
            #[cfg(target_os = "windows")]
            platform_publish_generation: next_platform_publish_generation(),
            #[cfg(target_os = "windows")]
            publication_state: DesktopMediaPublicationState::Empty,
            #[cfg(target_os = "windows")]
            initial_clear_done: false,
            #[cfg(not(target_os = "windows"))]
            last_snapshot: None,
            #[cfg(target_os = "windows")]
            last_desired_snapshot: None,
            #[cfg(target_os = "windows")]
            accepted_tokens: DesktopMediaAcceptedTokenStore::default(),
            #[cfg(target_os = "windows")]
            commands_enabled: true,
            #[cfg(not(target_os = "windows"))]
            control_store: Default::default(),
            init_error: None,
            applied_capabilities: None,
        }
    }

    #[allow(dead_code)]
    fn ready(sink: Box<dyn MediaControlSink>) -> Self {
        Self::ready_with_wake(sink, None)
    }

    fn ready_with_wake(sink: Box<dyn MediaControlSink>, wake_handle: Option<DesktopWakeBusHandle>) -> Self {
        let (event_tx, event_rx) = unbounded_channel();
        Self {
            state: DesktopMediaControlState::Ready,
            sink: Some(sink),
            event_tx,
            event_rx,
            wake_handle,
            #[cfg(not(target_os = "windows"))]
            last_metadata_key: None,
            #[cfg(not(target_os = "windows"))]
            last_playback_key: None,
            #[cfg(target_os = "windows")]
            desired_session_key: None,
            #[cfg(target_os = "windows")]
            base_applied_key: None,
            #[cfg(target_os = "windows")]
            playback_applied_key: None,
            #[cfg(target_os = "windows")]
            artwork_applied_key: None,
            #[cfg(target_os = "windows")]
            suppressed_artwork_key: None,
            #[cfg(target_os = "windows")]
            base_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            playback_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            artwork_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            clear_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            base_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            playback_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            artwork_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            clear_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            retry_deadlines_to_schedule: Vec::new(),
            #[cfg(target_os = "windows")]
            platform_publish_generation: next_platform_publish_generation(),
            #[cfg(target_os = "windows")]
            publication_state: DesktopMediaPublicationState::Empty,
            #[cfg(target_os = "windows")]
            initial_clear_done: false,
            #[cfg(not(target_os = "windows"))]
            last_snapshot: None,
            #[cfg(target_os = "windows")]
            last_desired_snapshot: None,
            #[cfg(target_os = "windows")]
            accepted_tokens: DesktopMediaAcceptedTokenStore::default(),
            #[cfg(target_os = "windows")]
            commands_enabled: true,
            #[cfg(not(target_os = "windows"))]
            control_store: Default::default(),
            init_error: None,
            applied_capabilities: None,
        }
    }

    fn ready_with_channel(
        sink: Box<dyn MediaControlSink>,
        event_tx: UnboundedSender<DesktopMediaRawEvent>,
        event_rx: UnboundedReceiver<DesktopMediaRawEvent>,
        wake_handle: Option<DesktopWakeBusHandle>,
        #[cfg(target_os = "windows")] accepted_tokens: DesktopMediaAcceptedTokenStore,
    ) -> Self {
        Self {
            state: DesktopMediaControlState::Ready,
            sink: Some(sink),
            event_tx,
            event_rx,
            wake_handle,
            #[cfg(not(target_os = "windows"))]
            last_metadata_key: None,
            #[cfg(not(target_os = "windows"))]
            last_playback_key: None,
            #[cfg(target_os = "windows")]
            desired_session_key: None,
            #[cfg(target_os = "windows")]
            base_applied_key: None,
            #[cfg(target_os = "windows")]
            playback_applied_key: None,
            #[cfg(target_os = "windows")]
            artwork_applied_key: None,
            #[cfg(target_os = "windows")]
            suppressed_artwork_key: None,
            #[cfg(target_os = "windows")]
            base_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            playback_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            artwork_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            clear_retry: StageRetry::default(),
            #[cfg(target_os = "windows")]
            base_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            playback_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            artwork_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            clear_scheduled_deadline: None,
            #[cfg(target_os = "windows")]
            retry_deadlines_to_schedule: Vec::new(),
            #[cfg(target_os = "windows")]
            platform_publish_generation: next_platform_publish_generation(),
            #[cfg(target_os = "windows")]
            publication_state: DesktopMediaPublicationState::Empty,
            #[cfg(target_os = "windows")]
            initial_clear_done: false,
            #[cfg(not(target_os = "windows"))]
            last_snapshot: None,
            #[cfg(target_os = "windows")]
            last_desired_snapshot: None,
            #[cfg(target_os = "windows")]
            accepted_tokens,
            #[cfg(target_os = "windows")]
            commands_enabled: true,
            #[cfg(not(target_os = "windows"))]
            control_store: Default::default(),
            init_error: None,
            applied_capabilities: None,
        }
    }

    #[allow(dead_code)]
    fn from_init_result(result: Result<Box<dyn MediaControlSink>>) -> Self {
        Self::from_init_result_with_wake(result, None)
    }

    fn from_init_result_with_wake(
        result: Result<Box<dyn MediaControlSink>>,
        wake_handle: Option<DesktopWakeBusHandle>,
    ) -> Self {
        match result {
            Ok(sink) => Self::ready_with_wake(sink, wake_handle),
            Err(_error) => {
                let (event_tx, event_rx) = unbounded_channel();
                Self {
                    state: DesktopMediaControlState::Disabled,
                    sink: None,
                    event_tx,
                    event_rx,
                    wake_handle,
                    #[cfg(not(target_os = "windows"))]
                    last_metadata_key: None,
                    #[cfg(not(target_os = "windows"))]
                    last_playback_key: None,
                    #[cfg(target_os = "windows")]
                    desired_session_key: None,
                    #[cfg(target_os = "windows")]
                    base_applied_key: None,
                    #[cfg(target_os = "windows")]
                    playback_applied_key: None,
                    #[cfg(target_os = "windows")]
                    artwork_applied_key: None,
                    #[cfg(target_os = "windows")]
                    suppressed_artwork_key: None,
                    #[cfg(target_os = "windows")]
                    base_retry: StageRetry::default(),
                    #[cfg(target_os = "windows")]
                    playback_retry: StageRetry::default(),
                    #[cfg(target_os = "windows")]
                    artwork_retry: StageRetry::default(),
                    #[cfg(target_os = "windows")]
                    clear_retry: StageRetry::default(),
                    #[cfg(target_os = "windows")]
                    base_scheduled_deadline: None,
                    #[cfg(target_os = "windows")]
                    playback_scheduled_deadline: None,
                    #[cfg(target_os = "windows")]
                    artwork_scheduled_deadline: None,
                    #[cfg(target_os = "windows")]
                    clear_scheduled_deadline: None,
                    #[cfg(target_os = "windows")]
                    retry_deadlines_to_schedule: Vec::new(),
                    #[cfg(target_os = "windows")]
                    platform_publish_generation: next_platform_publish_generation(),
                    #[cfg(target_os = "windows")]
                    publication_state: DesktopMediaPublicationState::Empty,
                    #[cfg(target_os = "windows")]
                    initial_clear_done: false,
                    #[cfg(not(target_os = "windows"))]
                    last_snapshot: None,
                    #[cfg(target_os = "windows")]
                    last_desired_snapshot: None,
                    #[cfg(target_os = "windows")]
                    accepted_tokens: DesktopMediaAcceptedTokenStore::default(),
                    #[cfg(target_os = "windows")]
                    commands_enabled: true,
                    #[cfg(not(target_os = "windows"))]
                    control_store: Default::default(),
                    init_error: Some("platform_init_failed".to_string()),
                    applied_capabilities: None,
                }
            }
        }
    }

    pub(crate) fn state(&self) -> DesktopMediaControlState {
        self.state
    }

    pub(crate) fn init_error(&self) -> Option<&str> {
        self.init_error.as_deref()
    }

    #[cfg(test)]
    fn session_count(&self) -> usize {
        usize::from(self.sink.is_some())
    }

    #[cfg(test)]
    fn on_window_hidden_to_tray(&mut self) {}

    #[cfg(not(target_os = "windows"))]
    pub(crate) fn set_control_identity(&self, identity: Option<DesktopMediaControlIdentity>) {
        *self.control_store.write().unwrap_or_else(|error| error.into_inner()) = identity;
    }

    pub(crate) fn event_sender(&self) -> UnboundedSender<DesktopMediaRawEvent> {
        self.event_tx.clone()
    }

    pub(crate) fn event_wake_handle(&self) -> Option<DesktopWakeBusHandle> {
        self.wake_handle.clone()
    }

    pub(crate) fn drain_raw_events(&mut self) -> Vec<DesktopMediaRawEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.event_rx.try_recv() {
            events.push(event);
        }
        events
    }

    #[cfg(not(target_os = "windows"))]
    pub(crate) fn publish_snapshot(&mut self, snapshot: &DesktopMediaSnapshot) -> Result<()> {
        let metadata_key = metadata_publish_key(snapshot);
        let playback_key = playback_publish_key(snapshot);
        let metadata_changed = self.last_metadata_key.as_ref() != Some(&metadata_key);
        let playback_changed = self.last_playback_key.as_ref() != Some(&playback_key);

        if !metadata_changed && !playback_changed {
            return Ok(());
        }

        let Some(sink) = self.sink.as_mut() else {
            return Err(anyhow!("desktop media runtime has no active sink"));
        };

        tracing::trace!(
            platform = std::env::consts::OS,
            event = "runtime_publish_snapshot",
            metadata_changed,
            playback_changed,
            zone_id = %snapshot.zone_id,
            cover_url_present = snapshot.cover_url.is_some(),
            position_ms = ?snapshot.position_ms,
            duration_ms = ?snapshot.duration_ms,
            playback_state = ?snapshot.playback_state,
            progress_held = snapshot.progress_held,
            "desktop_media: runtime publishing snapshot"
        );
        if metadata_changed {
            sink.set_metadata(metadata_from_snapshot(snapshot))?;
            self.last_metadata_key = Some(metadata_key);
        }
        if metadata_changed || playback_changed {
            sink.set_playback(playback_from_snapshot(snapshot))?;
            self.last_playback_key = Some(playback_key);
            self.last_snapshot = Some(snapshot.clone());
        }
        Ok(())
    }

    #[cfg(all(test, target_os = "windows"))]
    pub(crate) fn publish_snapshot(&mut self, snapshot: &DesktopMediaSnapshot) -> Result<()> {
        use lianyin_share::structs::player_state::AuthorityLifecyclePhase;

        let session_key = MvpDesktopMediaSessionKey {
            attempt_key: MvpDesktopMediaAttemptKey {
                control_authority_revision: 1,
                local_generation: 1,
                target: crate::zone_test_support::target(snapshot.zone_id.clone()),
                remote: None,
                authority_phase: AuthorityLifecyclePhase::Active,
            },
            content_identity: crate::plugin::desktop_media::session::DesktopMediaContentIdentity::Music(
                snapshot.music_id.clone().unwrap_or_default(),
            ),
            play_cursor: None,
            entry: None,
        };
        let desired = DesktopMediaDesiredSnapshot {
            session_key,
            metadata: base_metadata_from_snapshot(snapshot),
            playback: playback_fields_from_snapshot(snapshot),
            cover_url: snapshot.cover_url.clone(),
        };
        self.publish_desired_snapshot_at(&desired, Instant::now())
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn publish_desired_snapshot(&mut self, snapshot: &DesktopMediaDesiredSnapshot) -> Result<()> {
        self.publish_desired_snapshot_at(snapshot, Instant::now())
    }

    #[cfg(target_os = "windows")]
    fn publish_desired_snapshot_at(&mut self, snapshot: &DesktopMediaDesiredSnapshot, now: Instant) -> Result<()> {
        let session_key = &snapshot.session_key;
        let requested_artwork_key = artwork_request_key(session_key, snapshot);
        if snapshot.cover_url.is_some() && self.suppressed_artwork_key.as_ref() == Some(&requested_artwork_key) {
            let mut artwork_free = snapshot.clone();
            artwork_free.cover_url = None;
            return self.publish_desired_snapshot_at(&artwork_free, now);
        }
        let exact_artwork_removed = self.last_desired_snapshot.as_ref().is_some_and(|previous| {
            previous.session_key == *session_key && previous.cover_url.is_some() && snapshot.cover_url.is_none()
        });
        if exact_artwork_removed {
            return self.rebuild_without_artwork_after_clear(snapshot, now);
        }
        if self.desired_session_key.as_ref() != Some(session_key) {
            self.accepted_tokens.replace(None);
            self.platform_publish_generation = self.platform_publish_generation.saturating_add(1);
            self.invalidate_publish_retries();
            self.desired_session_key = Some(session_key.clone());
        }

        self.publication_state = DesktopMediaPublicationState::Publishing;
        self.last_desired_snapshot = Some(snapshot.clone());
        let base_key = base_applied_key(session_key, snapshot);
        let playback_key = playback_applied_key(session_key, snapshot);
        let artwork_key = artwork_request_key(session_key, snapshot);
        if self.base_applied_key.as_ref() != Some(&base_key)
            || self.playback_applied_key.as_ref() != Some(&playback_key)
        {
            self.accepted_tokens.replace(None);
        }
        if self.base_applied_key.as_ref() != Some(&base_key) {
            self.base_retry.mark_dirty();
            self.playback_retry.mark_dirty();
        }
        if self.playback_applied_key.as_ref() != Some(&playback_key) {
            self.playback_retry.mark_dirty();
        }
        if self.artwork_applied_key.as_ref() != Some(&artwork_key) {
            self.artwork_retry.mark_dirty();
        }

        self.apply_windows_publish_stages(now)?;
        self.refresh_accepted_token();
        if self.base_applied_key.as_ref() == Some(&base_key)
            && self.playback_applied_key.as_ref() == Some(&playback_key)
            && self.artwork_applied_key.as_ref() == Some(&artwork_key)
        {
            self.publication_state = DesktopMediaPublicationState::Published;
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    fn rebuild_without_artwork_after_clear(
        &mut self,
        snapshot: &DesktopMediaDesiredSnapshot,
        now: Instant,
    ) -> Result<()> {
        self.clear_at(now)?;
        let session_key = snapshot.session_key.clone();
        self.desired_session_key = Some(session_key.clone());
        self.last_desired_snapshot = Some(snapshot.clone());
        self.base_retry.mark_dirty();
        self.playback_retry.mark_dirty();
        self.artwork_applied_key = Some(artwork_request_key(&session_key, snapshot));
        self.artwork_retry.record_success();
        self.publication_state = DesktopMediaPublicationState::Publishing;
        self.apply_windows_publish_stages(now)?;
        self.refresh_accepted_token();
        if self.ready_session_fully_applied(&session_key) {
            self.publication_state = DesktopMediaPublicationState::Published;
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn set_commands_enabled(&mut self, enabled: bool) {
        self.commands_enabled = enabled;
        self.refresh_accepted_token();
    }

    #[cfg(target_os = "windows")]
    fn refresh_accepted_token(&self) {
        if !self.commands_enabled {
            self.accepted_tokens.replace(None);
            return;
        }
        let Some(desired) = self.last_desired_snapshot.as_ref() else {
            self.accepted_tokens.replace(None);
            return;
        };
        let key = &desired.session_key;
        let exact = self.desired_session_key.as_ref() == Some(key)
            && self.base_applied_key.as_ref() == Some(&base_applied_key(key, desired))
            && self.playback_applied_key.as_ref() == Some(&playback_applied_key(key, desired))
            && !self.clear_retry.dirty;
        self.accepted_tokens.replace(exact.then(|| key.clone()));
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn ready_session_fully_applied(&self, key: &MvpDesktopMediaSessionKey) -> bool {
        let Some(desired) = self.last_desired_snapshot.as_ref() else {
            return false;
        };
        if &desired.session_key != key || self.desired_session_key.as_ref() != Some(key) {
            return false;
        }
        let expected_base = base_applied_key(key, desired);
        let expected_playback = playback_applied_key(key, desired);
        self.base_applied_key.as_ref() == Some(&expected_base)
            && self.playback_applied_key.as_ref() == Some(&expected_playback)
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn accepted_session_key(&self) -> Option<MvpDesktopMediaSessionKey> {
        self.accepted_tokens.current()
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn release_suppressed_artwork_for_downloaded(&mut self, cover_hashes: &[String]) -> bool {
        let Some(suppressed) = self.suppressed_artwork_key.as_ref() else {
            return false;
        };
        if self.desired_session_key.as_ref() != Some(&suppressed.session_key) {
            return false;
        }
        let matched = cover_hashes.iter().any(|cover_hash| {
            file_url_from_path(&cover_path_from_hash(cover_hash)).as_deref() == Some(suppressed.cover_key.as_str())
        });
        if matched {
            self.suppressed_artwork_key = None;
        }
        matched
    }

    #[cfg(target_os = "windows")]
    fn apply_windows_publish_stages(&mut self, now: Instant) -> Result<()> {
        if self.sink.is_none() {
            return Err(anyhow!("desktop_media_sink_unavailable"));
        }
        let Some(snapshot) = self.last_desired_snapshot.clone() else {
            return Ok(());
        };
        let Some(session_key) = self.desired_session_key.clone() else {
            return Ok(());
        };

        if self.base_retry.ready(now) {
            let metadata = snapshot.metadata.clone();
            let result = self
                .sink
                .as_mut()
                .ok_or_else(|| anyhow!("desktop_media_sink_unavailable"))?
                .replace_base_metadata(&metadata);
            match result {
                Ok(()) => {
                    self.base_applied_key = Some(DesktopMediaBaseAppliedKey {
                        session_key: session_key.clone(),
                        metadata,
                    });
                    self.record_stage_success(DesktopMediaPublishStage::Base);
                }
                Err(_) => {
                    self.record_stage_failure(DesktopMediaPublishStage::Base, now);
                    tracing::warn!(
                        stage = "base",
                        reason = "platform_metadata_failed",
                        "desktop_media: publication stage failed"
                    );
                }
            }
        }

        if self.playback_retry.ready(now) {
            let playback = snapshot.playback.clone();
            let result = self
                .sink
                .as_mut()
                .ok_or_else(|| anyhow!("desktop_media_sink_unavailable"))?
                .set_playback(playback.clone());
            match result {
                Ok(()) => {
                    self.playback_applied_key = Some(DesktopMediaPlaybackAppliedKey {
                        session_key: session_key.clone(),
                        playback,
                    });
                    self.record_stage_success(DesktopMediaPublishStage::Playback);
                }
                Err(_) => {
                    self.record_stage_failure(DesktopMediaPublishStage::Playback, now);
                    tracing::warn!(
                        stage = "playback",
                        reason = "platform_playback_failed",
                        "desktop_media: publication stage failed"
                    );
                }
            }
        }

        if self.artwork_retry.ready(now) {
            let artwork_key = artwork_request_key(&session_key, &snapshot);
            if self.suppressed_artwork_key.as_ref() == Some(&artwork_key) {
                self.record_stage_success(DesktopMediaPublishStage::Artwork);
                return Ok(());
            }
            let result = self
                .sink
                .as_mut()
                .ok_or_else(|| anyhow!("desktop_media_sink_unavailable"))?
                .set_artwork(snapshot.cover_url.as_deref());
            match result {
                Ok(()) => {
                    self.artwork_applied_key = Some(artwork_key);
                    self.record_stage_success(DesktopMediaPublishStage::Artwork);
                }
                Err(error) => {
                    let category = error.to_string();
                    if matches!(
                        category.as_str(),
                        "invalid_file_url"
                            | "artwork_missing"
                            | "artwork_access_denied"
                            | "artwork_too_large"
                            | "artwork_decode_failed"
                    ) {
                        self.suppressed_artwork_key = Some(artwork_key);
                        self.record_stage_success(DesktopMediaPublishStage::Artwork);
                        tracing::warn!(stage = "artwork", reason = %category, "desktop_media: deterministic artwork failure suppressed");
                        let mut artwork_free = snapshot.clone();
                        artwork_free.cover_url = None;
                        return self.rebuild_without_artwork_after_clear(&artwork_free, now);
                    } else {
                        self.record_stage_failure(DesktopMediaPublishStage::Artwork, now);
                        tracing::warn!(
                            stage = "artwork",
                            reason = "platform_artwork_failed",
                            "desktop_media: publication stage failed"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    fn retry_mut(&mut self, stage: DesktopMediaPublishStage) -> &mut StageRetry {
        match stage {
            DesktopMediaPublishStage::Base => &mut self.base_retry,
            DesktopMediaPublishStage::Playback => &mut self.playback_retry,
            DesktopMediaPublishStage::Artwork => &mut self.artwork_retry,
            DesktopMediaPublishStage::Clear => &mut self.clear_retry,
        }
    }

    #[cfg(target_os = "windows")]
    fn scheduled_deadline_mut(&mut self, stage: DesktopMediaPublishStage) -> &mut Option<DesktopMediaRetryDeadline> {
        match stage {
            DesktopMediaPublishStage::Base => &mut self.base_scheduled_deadline,
            DesktopMediaPublishStage::Playback => &mut self.playback_scheduled_deadline,
            DesktopMediaPublishStage::Artwork => &mut self.artwork_scheduled_deadline,
            DesktopMediaPublishStage::Clear => &mut self.clear_scheduled_deadline,
        }
    }

    #[cfg(target_os = "windows")]
    fn record_stage_failure(&mut self, stage: DesktopMediaPublishStage, now: Instant) {
        let (attempt, next_at) = {
            let retry = self.retry_mut(stage);
            let delay = retry.record_failure(now);
            (retry.attempt, now + delay)
        };
        let token = DesktopMediaRetryDeadline {
            owner_generation: self.platform_publish_generation,
            stage: DesktopMediaRetryStage::Publish(stage),
            attempt,
            next_at,
            attempt_key: None,
        };
        let scheduled = self.scheduled_deadline_mut(stage);
        if scheduled.as_ref() != Some(&token) {
            *scheduled = Some(token.clone());
            self.retry_deadlines_to_schedule.push(token);
        }
    }

    #[cfg(target_os = "windows")]
    fn record_stage_success(&mut self, stage: DesktopMediaPublishStage) {
        self.retry_mut(stage).record_success();
        *self.scheduled_deadline_mut(stage) = None;
    }

    #[cfg(target_os = "windows")]
    fn invalidate_publish_retries(&mut self) {
        self.base_retry = StageRetry::default();
        self.playback_retry = StageRetry::default();
        self.artwork_retry = StageRetry::default();
        self.clear_retry = StageRetry::default();
        self.base_scheduled_deadline = None;
        self.playback_scheduled_deadline = None;
        self.artwork_scheduled_deadline = None;
        self.clear_scheduled_deadline = None;
        self.retry_deadlines_to_schedule.clear();
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn take_retry_deadlines_to_schedule(&mut self) -> Vec<DesktopMediaRetryDeadline> {
        std::mem::take(&mut self.retry_deadlines_to_schedule)
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn handle_retry_deadline(&mut self, token: DesktopMediaRetryDeadline) {
        self.handle_retry_deadline_at(token, Instant::now());
    }

    #[cfg(target_os = "windows")]
    fn handle_retry_deadline_at(&mut self, token: DesktopMediaRetryDeadline, now: Instant) {
        if token.owner_generation != self.platform_publish_generation || token.next_at > now {
            return;
        }
        let DesktopMediaRetryStage::Publish(stage) = token.stage else {
            return;
        };
        if self.scheduled_deadline_mut(stage).as_ref() != Some(&token) {
            return;
        }
        let retry_matches = {
            let retry = self.retry_mut(stage);
            retry.attempt == token.attempt && retry.next_at == Some(token.next_at)
        };
        if !retry_matches {
            return;
        }
        *self.scheduled_deadline_mut(stage) = None;

        if stage == DesktopMediaPublishStage::Clear {
            let _ = self.apply_windows_clear(now);
        } else {
            let _ = self.apply_windows_publish_stages(now);
            self.refresh_accepted_token();
        }
    }

    #[cfg(target_os = "windows")]
    fn apply_windows_clear(&mut self, now: Instant) -> Result<()> {
        if !self.clear_retry.ready(now) {
            return Ok(());
        }
        let result = self
            .sink
            .as_mut()
            .ok_or_else(|| anyhow!("desktop_media_sink_unavailable"))?
            .clear_all();
        match result {
            Ok(()) => {
                self.record_stage_success(DesktopMediaPublishStage::Clear);
                self.base_applied_key = None;
                self.playback_applied_key = None;
                self.artwork_applied_key = None;
                self.last_desired_snapshot = None;
                self.initial_clear_done = true;
                self.publication_state = DesktopMediaPublicationState::Empty;
                Ok(())
            }
            Err(_) => {
                self.record_stage_failure(DesktopMediaPublishStage::Clear, now);
                self.publication_state = DesktopMediaPublicationState::Clearing;
                tracing::warn!(
                    stage = "clear",
                    reason = "platform_clear_failed",
                    "desktop_media: publication stage failed"
                );
                Err(anyhow!("platform_clear_failed"))
            }
        }
    }

    #[cfg(target_os = "windows")]
    fn clear_at(&mut self, now: Instant) -> Result<()> {
        self.accepted_tokens.replace(None);
        if self.desired_session_key.is_none() && self.initial_clear_done {
            return Ok(());
        }
        if self.desired_session_key.take().is_some() {
            self.platform_publish_generation = self.platform_publish_generation.saturating_add(1);
        }
        self.base_retry = StageRetry::default();
        self.playback_retry = StageRetry::default();
        self.artwork_retry = StageRetry::default();
        self.base_scheduled_deadline = None;
        self.playback_scheduled_deadline = None;
        self.artwork_scheduled_deadline = None;
        self.retry_deadlines_to_schedule.clear();
        self.clear_retry.mark_dirty();
        self.publication_state = DesktopMediaPublicationState::Clearing;
        self.apply_windows_clear(now)
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn clear_if_needed(&mut self) -> Result<()> {
        self.clear_at(Instant::now())
    }

    #[cfg(not(target_os = "windows"))]
    pub(crate) fn clear(&mut self) -> Result<()> {
        let Some(sink) = self.sink.as_mut() else {
            return Err(anyhow!("desktop media runtime has no active sink"));
        };
        let result = sink.clear();
        self.last_metadata_key = None;
        self.last_playback_key = None;
        self.last_snapshot = None;
        result
    }
}

#[cfg(not(target_os = "windows"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct DesktopMediaMetadataPublishKey {
    background: Option<lianyin_share::structs::player_state::PlaybackBackgroundIdentity>,
    title: String,
    artist: String,
    album: Option<String>,
    duration_ms: Option<u64>,
    cover_url: Option<String>,
    zone_id: String,
    music_id: Option<String>,
    cover_hash: Option<String>,
}

#[cfg(not(target_os = "windows"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct DesktopMediaPlaybackPublishKey {
    position_ms: Option<u64>,
    playback_state: Option<PlaybackState>,
    progress_held: bool,
}

impl Drop for DesktopMediaRuntime {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        self.accepted_tokens.replace(None);
        if let Some(sink) = self.sink.as_mut() {
            let _ = sink.detach();
        }
    }
}

#[cfg(test)]
struct TestMediaSink;

#[cfg(all(test, target_os = "windows"))]
struct PrivacyCanaryMediaSink {
    wrapped_error: String,
}

#[cfg(test)]
#[cfg(not(target_os = "windows"))]
impl MediaControlSink for TestMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn set_playback(&mut self, _playback: MediaPlayback) -> Result<()> {
        Ok(())
    }

    fn set_metadata(&mut self, _metadata: MediaMetadata<'_>) -> Result<()> {
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
impl DesktopMediaRuntime {
    pub(crate) fn ready_for_test() -> Self {
        Self::ready(Box::new(TestMediaSink))
    }

    pub(crate) fn ready_for_test_with_wake(wake_handle: Option<DesktopWakeBusHandle>) -> Self {
        Self::ready_with_wake(Box::new(TestMediaSink), wake_handle)
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn privacy_canary_for_test(wrapped_error: String) -> Self {
        Self::ready(Box::new(PrivacyCanaryMediaSink { wrapped_error }))
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn handle_retry_deadline_for_test(&mut self, token: DesktopMediaRetryDeadline, now: Instant) {
        self.handle_retry_deadline_at(token, now);
    }

    pub(crate) fn disabled_for_test() -> Self {
        Self::from_init_result(Err(anyhow!("disabled for test")))
    }

    #[cfg(not(target_os = "windows"))]
    pub(crate) fn last_snapshot_for_test(&self) -> Option<&DesktopMediaSnapshot> {
        self.last_snapshot.as_ref()
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn last_snapshot_for_test(&self) -> Option<&DesktopMediaDesiredSnapshot> {
        self.last_desired_snapshot.as_ref()
    }
}

pub(crate) fn map_media_control_event(event: MediaControlEvent, _current_position: Option<Duration>) -> EventMapping {
    match event {
        MediaControlEvent::Play => EventMapping::Dispatch(SystemMediaCommand::Play),
        MediaControlEvent::Pause => EventMapping::Dispatch(SystemMediaCommand::Pause),
        MediaControlEvent::Toggle => EventMapping::Dispatch(SystemMediaCommand::Toggle),
        MediaControlEvent::Stop => EventMapping::Dispatch(SystemMediaCommand::Stop),
        MediaControlEvent::Next => EventMapping::Dispatch(SystemMediaCommand::Next),
        MediaControlEvent::Previous => EventMapping::Dispatch(SystemMediaCommand::Previous),
        MediaControlEvent::SetPosition(position) => EventMapping::Dispatch(SystemMediaCommand::SeekTo {
            position_ms: position.0.as_millis().min(u128::from(u64::MAX)) as u64,
        }),
        MediaControlEvent::SeekBy(direction, duration) => EventMapping::Dispatch(SystemMediaCommand::SeekBy {
            delta_ms: signed_millis(direction, duration),
        }),
        MediaControlEvent::Seek(direction) => EventMapping::Dispatch(SystemMediaCommand::SeekBy {
            delta_ms: match direction {
                SeekDirection::Forward => 10_000,
                SeekDirection::Backward => -10_000,
            },
        }),
        MediaControlEvent::SetVolume(_)
        | MediaControlEvent::OpenUri(_)
        | MediaControlEvent::Raise
        | MediaControlEvent::Quit => EventMapping::Ignored,
    }
}

pub(crate) fn platform_event_log_category(event: &MediaControlEvent) -> &'static str {
    match event {
        MediaControlEvent::Play => "play",
        MediaControlEvent::Pause => "pause",
        MediaControlEvent::Toggle => "toggle",
        MediaControlEvent::Next => "next",
        MediaControlEvent::Previous => "previous",
        MediaControlEvent::Stop => "stop",
        MediaControlEvent::Seek(_) => "seek",
        MediaControlEvent::SeekBy(_, _) => "seek_by",
        MediaControlEvent::SetPosition(_) => "set_position",
        MediaControlEvent::SetVolume(_) => "set_volume",
        MediaControlEvent::OpenUri(_) => "open_uri",
        MediaControlEvent::Raise => "raise",
        MediaControlEvent::Quit => "quit",
    }
}

pub(crate) fn dispatch_context_for_event(
    display_position_ctx: Option<&PlaybackDisplayPositionContext>,
    command: &SystemMediaCommand,
) -> Option<PositionContext> {
    match command {
        SystemMediaCommand::SeekBy { .. } => display_position_ctx.map(position_context_from_display_clock),
        SystemMediaCommand::SeekTo { position_ms } => {
            display_position_ctx
                .map(position_context_from_display_clock)
                .or(Some(PositionContext {
                    can_seek: true,
                    current_ms: *position_ms,
                    total_ms: None,
                }))
        }
        _ => None,
    }
}

fn position_context_from_display_clock(ctx: &PlaybackDisplayPositionContext) -> PositionContext {
    PositionContext {
        can_seek: true,
        current_ms: ctx.position_ms,
        total_ms: (ctx.total_ms > 0).then_some(ctx.total_ms),
    }
}

pub(crate) fn create_desktop_media_runtime(world: &mut World) -> DesktopMediaRuntime {
    tracing::debug!(
        platform = std::env::consts::OS,
        state = "initializing",
        event = "init_start",
        mapped_action = "init_runtime",
        "desktop_media: init start"
    );

    let wake_handle = world.get_resource::<DesktopWakeBus>().map(|bus| bus.handle());
    let (event_tx, event_rx) = unbounded_channel();
    #[cfg(target_os = "windows")]
    let accepted_tokens = DesktopMediaAcceptedTokenStore::default();
    #[cfg(target_os = "windows")]
    let bridge = DesktopMediaEventBridge::new_with_dispatch_mode(
        event_tx.clone(),
        wake_handle.clone(),
        desktop_media_production_dispatch_mode(),
        accepted_tokens.clone(),
    );
    #[cfg(not(target_os = "windows"))]
    let control_store = DesktopMediaControlStore::default();
    #[cfg(not(target_os = "windows"))]
    let bridge = DesktopMediaEventBridge {
        control_store: Some(control_store.clone()),
        ..DesktopMediaEventBridge::new(event_tx.clone(), wake_handle.clone())
    };
    let Some(config) = desktop_platform_config(world) else {
        return DesktopMediaRuntime::pending_window_handle_with_wake(wake_handle);
    };
    #[cfg(target_os = "windows")]
    let sink = WindowsMediaSink::new(config, bridge).map(|sink| Box::new(sink) as Box<dyn MediaControlSink>);
    #[cfg(not(target_os = "windows"))]
    let sink = SouvlakiSink::new(config, bridge).map(|sink| Box::new(sink) as Box<dyn MediaControlSink>);
    match sink {
        Ok(sink) => {
            let mut runtime = DesktopMediaRuntime::ready_with_channel(
                sink,
                event_tx,
                event_rx,
                wake_handle,
                #[cfg(target_os = "windows")]
                accepted_tokens,
            );
            #[cfg(not(target_os = "windows"))]
            {
                runtime.control_store = control_store;
            }
            runtime
        }
        Err(error) => DesktopMediaRuntime::from_init_result_with_wake(Err(error), wake_handle),
    }
}

fn desktop_platform_config(_world: &mut World) -> Option<PlatformConfig<'static>> {
    #[cfg(target_os = "windows")]
    let hwnd = Some(extract_primary_window_hwnd(_world)?);
    #[cfg(not(target_os = "windows"))]
    let hwnd = None;

    Some(PlatformConfig {
        dbus_name: "lianyin",
        display_name: "涟音",
        hwnd,
    })
}

#[cfg(target_os = "windows")]
use bevy::window::{PrimaryWindow, Window};
#[cfg(target_os = "windows")]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
#[cfg(target_os = "windows")]
use std::ffi::c_void;

#[cfg(target_os = "windows")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DesktopWindowHandleDiagnostics {
    pub(crate) primary_window_entity_present: bool,
    pub(crate) fallback_window_entity_present: bool,
    pub(crate) winit_window_count: usize,
    pub(crate) entity_map_count: usize,
    pub(crate) matched_winit_window: bool,
}

#[cfg(target_os = "windows")]
fn primary_window_entity(world: &mut World) -> Option<Entity> {
    let mut query = world.query_filtered::<Entity, (With<Window>, With<PrimaryWindow>)>();
    query.iter(world).next()
}

#[cfg(target_os = "windows")]
fn fallback_window_entity(world: &mut World) -> Option<Entity> {
    let mut query = world.query_filtered::<Entity, With<Window>>();
    query.iter(world).next()
}

#[cfg(target_os = "windows")]
fn primary_or_fallback_window_entity(world: &mut World) -> Option<Entity> {
    primary_window_entity(world).or_else(|| fallback_window_entity(world))
}

#[cfg(target_os = "windows")]
pub(crate) fn desktop_window_handle_diagnostics(world: &mut World) -> DesktopWindowHandleDiagnostics {
    let primary_entity = primary_window_entity(world);
    let fallback_entity = fallback_window_entity(world);
    let selected_entity = primary_entity.or(fallback_entity);

    bevy_winit::WINIT_WINDOWS.with_borrow(|windows| DesktopWindowHandleDiagnostics {
        primary_window_entity_present: primary_entity.is_some(),
        fallback_window_entity_present: fallback_entity.is_some(),
        winit_window_count: windows.windows.len(),
        entity_map_count: windows.entity_to_winit.len(),
        matched_winit_window: selected_entity.is_some_and(|entity| windows.get_window(entity).is_some()),
    })
}

#[cfg(target_os = "windows")]
fn extract_primary_window_hwnd(world: &mut World) -> Option<*mut c_void> {
    let entity = primary_or_fallback_window_entity(world)?;
    bevy_winit::WINIT_WINDOWS.with_borrow(|windows| {
        let window = windows.get_window(entity)?;
        let handle = window.window_handle().ok()?.as_raw();
        match handle {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as *mut c_void),
            _ => None,
        }
    })
}

#[cfg(all(test, target_os = "windows"))]
fn base_metadata_from_snapshot(snapshot: &DesktopMediaSnapshot) -> DesktopMediaBaseMetadata {
    DesktopMediaBaseMetadata {
        title: snapshot.title.clone(),
        artist: snapshot.artist.clone(),
        album: snapshot.album.clone(),
        duration_ms: snapshot.duration_ms,
    }
}

#[cfg(all(test, target_os = "windows"))]
impl MediaControlSink for TestMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn replace_base_metadata(&mut self, _metadata: &DesktopMediaBaseMetadata) -> Result<()> {
        Ok(())
    }

    fn set_artwork(&mut self, _artwork: Option<&str>) -> Result<()> {
        Ok(())
    }

    fn set_playback(&mut self, _playback: DesktopMediaPlaybackFields) -> Result<()> {
        Ok(())
    }

    fn clear_all(&mut self) -> Result<()> {
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(all(test, target_os = "windows"))]
impl MediaControlSink for PrivacyCanaryMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn replace_base_metadata(&mut self, _metadata: &DesktopMediaBaseMetadata) -> Result<()> {
        Err(anyhow!(self.wrapped_error.clone()))
    }

    fn set_artwork(&mut self, _artwork: Option<&str>) -> Result<()> {
        Err(anyhow!(self.wrapped_error.clone()))
    }

    fn set_playback(&mut self, _playback: DesktopMediaPlaybackFields) -> Result<()> {
        Err(anyhow!(self.wrapped_error.clone()))
    }

    fn clear_all(&mut self) -> Result<()> {
        Err(anyhow!(self.wrapped_error.clone()))
    }

    fn detach(&mut self) -> Result<()> {
        Err(anyhow!(self.wrapped_error.clone()))
    }
}

#[cfg(any(test, not(target_os = "windows")))]
fn playback_fields_from_snapshot(snapshot: &DesktopMediaSnapshot) -> DesktopMediaPlaybackFields {
    DesktopMediaPlaybackFields {
        playback_state: snapshot.playback_state.unwrap_or(PlaybackState::Stopped),
        progress_held: snapshot.progress_held,
        position_ms: snapshot.position_ms,
    }
}

#[cfg(target_os = "windows")]
fn base_applied_key(
    session_key: &MvpDesktopMediaSessionKey,
    snapshot: &DesktopMediaDesiredSnapshot,
) -> DesktopMediaBaseAppliedKey {
    DesktopMediaBaseAppliedKey {
        session_key: session_key.clone(),
        metadata: snapshot.metadata.clone(),
    }
}

#[cfg(target_os = "windows")]
fn playback_applied_key(
    session_key: &MvpDesktopMediaSessionKey,
    snapshot: &DesktopMediaDesiredSnapshot,
) -> DesktopMediaPlaybackAppliedKey {
    DesktopMediaPlaybackAppliedKey {
        session_key: session_key.clone(),
        playback: snapshot.playback.clone(),
    }
}

#[cfg(target_os = "windows")]
fn artwork_request_key(
    session_key: &MvpDesktopMediaSessionKey,
    snapshot: &DesktopMediaDesiredSnapshot,
) -> ArtworkRequestKey {
    ArtworkRequestKey {
        session_key: session_key.clone(),
        cover_key: snapshot.cover_url.clone().unwrap_or_default(),
    }
}

fn media_playback_from_fields(fields: &DesktopMediaPlaybackFields) -> MediaPlayback {
    let progress = fields
        .position_ms
        .map(|position_ms| MediaPosition(Duration::from_millis(position_ms)));
    match fields.playback_state {
        PlaybackState::Playing if !fields.progress_held => MediaPlayback::Playing { progress },
        PlaybackState::Playing => MediaPlayback::Paused { progress },
        PlaybackState::Pausing | PlaybackState::Paused | PlaybackState::Buffering | PlaybackState::Error => {
            MediaPlayback::Paused { progress }
        }
        PlaybackState::Stopped => MediaPlayback::Stopped,
    }
}

#[cfg(not(target_os = "windows"))]
fn metadata_from_snapshot(snapshot: &DesktopMediaSnapshot) -> MediaMetadata<'_> {
    MediaMetadata {
        title: Some(snapshot.title.as_str()),
        album: snapshot.album.as_deref(),
        artist: Some(snapshot.artist.as_str()),
        cover_url: snapshot.cover_url.as_deref(),
        duration: snapshot.duration_ms.map(Duration::from_millis),
    }
}

#[cfg(not(target_os = "windows"))]
fn metadata_publish_key(snapshot: &DesktopMediaSnapshot) -> DesktopMediaMetadataPublishKey {
    DesktopMediaMetadataPublishKey {
        background: snapshot
            .playback_source
            .as_ref()
            .map(|source| source.background.clone()),
        title: snapshot.title.clone(),
        artist: snapshot.artist.clone(),
        album: snapshot.album.clone(),
        duration_ms: snapshot.duration_ms,
        cover_url: snapshot.cover_url.clone(),
        zone_id: snapshot.zone_id.clone(),
        music_id: snapshot.music_id.as_ref().map(|id| id.as_str().to_string()),
        cover_hash: snapshot.cover_hash.clone(),
    }
}

#[cfg(any(test, not(target_os = "windows")))]
fn playback_from_snapshot(snapshot: &DesktopMediaSnapshot) -> MediaPlayback {
    media_playback_from_fields(&playback_fields_from_snapshot(snapshot))
}

#[cfg(not(target_os = "windows"))]
fn playback_publish_key(snapshot: &DesktopMediaSnapshot) -> DesktopMediaPlaybackPublishKey {
    DesktopMediaPlaybackPublishKey {
        position_ms: snapshot.position_ms,
        playback_state: snapshot.playback_state,
        progress_held: snapshot.progress_held,
    }
}

fn signed_millis(direction: SeekDirection, duration: Duration) -> i64 {
    let millis = duration.as_millis().min(i64::MAX as u128) as i64;
    match direction {
        SeekDirection::Forward => millis,
        SeekDirection::Backward => -millis,
    }
}

#[cfg(any(test, not(target_os = "windows")))]
impl DesktopMediaPlayback {
    pub fn from_player_state(state: &PlayerState) -> Option<Self> {
        if state.playback_state == Some(PlaybackState::Stopped)
            || (state.playback_state == Some(PlaybackState::Error) && state.selection.is_none())
        {
            return None;
        }

        let has_track = state.music_id.is_some()
            || state.title.as_deref().is_some_and(|value| !value.is_empty())
            || state.artist.as_deref().is_some_and(|value| !value.is_empty())
            || state.album.as_deref().is_some_and(|value| !value.is_empty())
            || state.cover_hash.as_deref().is_some_and(|value| !value.is_empty());
        if !has_track {
            return None;
        }

        let is_song = crate::playback_display::uses_song_metadata(state);
        Some(Self {
            zone_id: state.zone_id.clone(),
            playback_source: state.playback_source.clone(),
            music_id: if is_song { state.music_id.clone() } else { None },
            cover_hash: if is_song || crate::playback_display::has_input_track(state) {
                state.cover_hash.clone().filter(|hash| !hash.is_empty())
            } else {
                None
            },
            title: state.title.clone(),
            artist: if is_song { state.artist.clone() } else { None },
            album: if is_song || crate::playback_display::has_input_track(state) {
                state.album.clone()
            } else {
                None
            },
            duration_ms: state
                .playback_position
                .as_ref()
                .and_then(|position| (position.total_ms > 0).then_some(position.total_ms)),
            position_ms: state.playback_position.as_ref().map(|position| position.current_ms),
            playback_state: state.playback_state,
            progress_held: state.playback_progress_held(),
        })
    }
}

#[cfg(test)]
mod tests {
    include!("runtime/tests.rs");
}
