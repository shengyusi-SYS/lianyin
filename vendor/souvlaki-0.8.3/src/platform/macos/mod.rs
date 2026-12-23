#![cfg(any(target_os = "macos", target_os = "ios"))]

use std::{ptr::NonNull, sync::Arc, time::Duration};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, GlobalQueueIdentifier};
use objc2::{rc::Retained, runtime::AnyObject, AnyThread};
use objc2_foundation::{NSData, NSMutableDictionary, NSNumber, NSSize, NSString};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemArtwork, MPMediaItemPropertyAlbumTitle,
    MPMediaItemPropertyArtist, MPMediaItemPropertyArtwork, MPMediaItemPropertyPlaybackDuration,
    MPMediaItemPropertyTitle, MPNowPlayingInfoCenter, MPNowPlayingInfoPropertyElapsedPlaybackTime,
    MPNowPlayingPlaybackState, MPRemoteCommand, MPRemoteCommandCenter, MPRemoteCommandEvent,
    MPRemoteCommandHandlerStatus,
};

use crate::{
    MediaCapabilities, MediaControlEvent, MediaMetadata, MediaPlayback, MediaPosition,
    PlatformConfig,
};

/// A platform-specific error.
#[derive(Debug)]
pub struct Error;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> Result<(), std::fmt::Error> {
        write!(f, "Error")
    }
}

impl std::error::Error for Error {}

struct Target {
    command: Retained<MPRemoteCommand>,
    token: Retained<AnyObject>,
    enabled: fn(MediaCapabilities) -> bool,
}

/// A handle to OS media controls.
pub struct MediaControls {
    targets: Vec<Target>,
    artwork_request: Option<Arc<()>>,
}

impl MediaControls {
    /// Create media controls with the specified config.
    pub fn new(_config: PlatformConfig) -> Result<Self, Error> {
        Ok(Self {
            targets: Vec::new(),
            artwork_request: None,
        })
    }

    /// Attach the media control events to a handler.
    pub fn attach<F>(&mut self, event_handler: F) -> Result<(), Error>
    where
        F: Fn(MediaControlEvent) + Send + Sync + 'static,
    {
        self.detach()?;
        let handler = Arc::new(event_handler);
        let mut bind =
            |command: Retained<MPRemoteCommand>,
             enabled: fn(MediaCapabilities) -> bool,
             event: fn(&MPRemoteCommandEvent) -> Option<MediaControlEvent>| {
                let handler = handler.clone();
                let callback = RcBlock::new(move |raw: NonNull<MPRemoteCommandEvent>| {
                    // SAFETY: MediaPlayer supplies an event valid for this invocation.
                    match event(unsafe { raw.as_ref() }) {
                        Some(action) => {
                            handler(action);
                            MPRemoteCommandHandlerStatus::Success
                        }
                        None => MPRemoteCommandHandlerStatus::CommandFailed,
                    }
                });
                // SAFETY: MediaPlayer copies the block. Keep the registration token
                // together with the command that issued it until detach.
                let token = unsafe { command.addTargetWithHandler(&callback) };
                self.targets.push(Target {
                    command,
                    token,
                    enabled,
                });
            };
        // SAFETY: all commands come from the process' shared command center.
        unsafe {
            let center = MPRemoteCommandCenter::sharedCommandCenter();
            bind(
                center.playCommand(),
                |c| c.play,
                |_| Some(MediaControlEvent::Play),
            );
            bind(
                center.pauseCommand(),
                |c| c.pause,
                |_| Some(MediaControlEvent::Pause),
            );
            bind(
                center.togglePlayPauseCommand(),
                |c| c.play || c.pause,
                |_| Some(MediaControlEvent::Toggle),
            );
            bind(
                center.nextTrackCommand(),
                |c| c.next,
                |_| Some(MediaControlEvent::Next),
            );
            bind(
                center.previousTrackCommand(),
                |c| c.previous,
                |_| Some(MediaControlEvent::Previous),
            );
            bind(
                center.changePlaybackPositionCommand().into_super(),
                |c| c.seek,
                |event| {
                    let position = event.downcast_ref::<MPChangePlaybackPositionCommandEvent>()?;
                    let time = Duration::try_from_secs_f64(position.positionTime()).ok()?;
                    Some(MediaControlEvent::SetPosition(MediaPosition(time)))
                },
            );
        }
        self.set_capabilities(MediaCapabilities::default())
    }

    /// Detach only the registrations made by this handle.
    pub fn detach(&mut self) -> Result<(), Error> {
        self.artwork_request = None;
        for target in self.targets.drain(..) {
            // SAFETY: the token belongs to this command.
            unsafe {
                target.command.setEnabled(false);
                target.command.removeTarget(Some(&target.token));
            }
        }
        Ok(())
    }

    /// Update the existing remote command handlers' availability.
    pub fn set_capabilities(&mut self, capabilities: MediaCapabilities) -> Result<(), Error> {
        for target in &self.targets {
            unsafe { target.command.setEnabled((target.enabled)(capabilities)) };
        }
        Ok(())
    }

    /// Set the current playback status.
    pub fn set_playback(&mut self, playback: MediaPlayback) -> Result<(), Error> {
        let (state, progress) = match playback {
            MediaPlayback::Stopped => (MPNowPlayingPlaybackState::Stopped, None),
            MediaPlayback::Paused { progress } => (MPNowPlayingPlaybackState::Paused, progress),
            MediaPlayback::Playing { progress } => (MPNowPlayingPlaybackState::Playing, progress),
        };
        unsafe {
            MPNowPlayingInfoCenter::defaultCenter().setPlaybackState(state);
            if let Some(progress) = progress {
                update_info(
                    MPNowPlayingInfoPropertyElapsedPlaybackTime,
                    &NSNumber::numberWithDouble(progress.0.as_secs_f64()),
                );
            }
        }
        Ok(())
    }

    /// Replace metadata immediately. A late image must not replace a newer cover.
    pub fn set_metadata(&mut self, metadata: MediaMetadata) -> Result<(), Error> {
        self.artwork_request = None;
        let info = NSMutableDictionary::<NSString, AnyObject>::new();
        // SAFETY: the MediaPlayer string keys accept these NSString / NSNumber values.
        unsafe {
            for (key, value) in [
                (MPMediaItemPropertyTitle, metadata.title),
                (MPMediaItemPropertyArtist, metadata.artist),
                (MPMediaItemPropertyAlbumTitle, metadata.album),
            ] {
                if let Some(value) = value {
                    info.insert(key, &NSString::from_str(value));
                }
            }
            if let Some(duration) = metadata.duration {
                info.insert(
                    MPMediaItemPropertyPlaybackDuration,
                    &NSNumber::numberWithDouble(duration.as_secs_f64()),
                );
            }
            MPNowPlayingInfoCenter::defaultCenter().setNowPlayingInfo(Some(&info));
        }
        if let Some(url) = metadata.cover_url {
            let request = self.artwork_request.insert(Arc::new(()));
            let current = Arc::downgrade(request);
            let url = url.to_owned();
            let priority = GlobalQueueIdentifier::Priority(DispatchQueueGlobalPriority::Default);
            DispatchQueue::global_queue(priority).exec_async(move || {
                let Some(bytes) = read_artwork(&url) else {
                    return;
                };
                DispatchQueue::main().exec_async(move || {
                    let Some(_request) = current.upgrade() else {
                        return;
                    };
                    if let Some(artwork) = artwork(&NSData::from_vec(bytes)) {
                        unsafe { update_info(MPMediaItemPropertyArtwork, &artwork) };
                    }
                });
            });
        }
        Ok(())
    }
}

fn update_info(key: &NSString, value: &AnyObject) {
    // SAFETY: the dictionary has the same NSString keys and retained values
    // as the current now-playing info. Keep unrelated playback fields intact.
    unsafe {
        let center = MPNowPlayingInfoCenter::defaultCenter();
        let info = NSMutableDictionary::<NSString, AnyObject>::new();
        if let Some(previous) = center.nowPlayingInfo() {
            info.addEntriesFromDictionary(&previous);
        }
        info.insert(key, value);
        center.setNowPlayingInfo(Some(&info));
    }
}

#[cfg(target_os = "macos")]
fn read_artwork(url: &str) -> Option<Vec<u8>> {
    let url = objc2_foundation::NSURL::URLWithString(&NSString::from_str(url))?;
    if url.isFileURL() {
        return std::fs::read(url.to_file_path()?).ok();
    }
    Some(NSData::dataWithContentsOfURL(&url)?.to_vec())
}

#[cfg(target_os = "ios")]
fn read_artwork(path: &str) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

#[cfg(target_os = "macos")]
fn artwork(data: &NSData) -> Option<Retained<MPMediaItemArtwork>> {
    use objc2_app_kit::NSImage;
    let image = NSImage::initWithData(NSImage::alloc(), data)?;
    let size = image.size();
    let request = RcBlock::new(move |_: NSSize| NonNull::from(&*image));
    // SAFETY: the copied block retains the NSImage for each system request.
    unsafe {
        Some(MPMediaItemArtwork::initWithBoundsSize_requestHandler(
            MPMediaItemArtwork::alloc(),
            size,
            &request,
        ))
    }
}

#[cfg(target_os = "ios")]
fn artwork(data: &NSData) -> Option<Retained<MPMediaItemArtwork>> {
    let image = objc2_ui_kit::UIImage::imageWithData(data)?;
    // SAFETY: the generated NSImage method is macOS-only. This is the iOS
    // UIImage block ABI, with the same ownership as the macOS handler.
    unsafe {
        let size = image.size();
        let request = RcBlock::new(move |_: NSSize| NonNull::from(&*image));
        Some(
            objc2::msg_send![MPMediaItemArtwork::alloc(), initWithBoundsSize: size, requestHandler: &*request],
        )
    }
}
