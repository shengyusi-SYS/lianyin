//! MediaPlayer objects are owned and released on UIKit's main thread.
use std::{
    cell::RefCell,
    marker::PhantomData,
    ptr::NonNull,
    rc::Rc,
    sync::{Arc, Weak},
};

use block2::RcBlock;
use lianyin_share::structs::invoke::SystemMediaTransportCommand;
use objc2::{
    AnyThread, MainThreadMarker, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObjectProtocol, ProtocolObject},
};
use objc2_foundation::{NSData, NSDictionary, NSNotification, NSNotificationCenter, NSNumber, NSSize, NSString};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemArtwork, MPMediaItemPropertyAlbumTitle, MPMediaItemPropertyArtist,
    MPMediaItemPropertyArtwork, MPMediaItemPropertyPlaybackDuration, MPMediaItemPropertyTitle, MPNowPlayingInfoCenter,
    MPNowPlayingInfoPropertyElapsedPlaybackTime, MPNowPlayingInfoPropertyPlaybackRate, MPRemoteCommand,
    MPRemoteCommandCenter, MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
};
use objc2_ui_kit::{
    UIApplication, UIApplicationDidBecomeActiveNotification, UIApplicationDidEnterBackgroundNotification,
    UIApplicationState, UIImage,
};

use super::runtime::{Publication, Runtime};
use crate::plugin::system_media::publish_token::PublishToken;

struct Target {
    command: Retained<MPRemoteCommand>,
    target: Retained<AnyObject>,
}

impl Drop for Target {
    fn drop(&mut self) {
        // SAFETY: this target came from this command; no other app/plugin target is removed.
        unsafe {
            self.command.removeTarget(Some(&self.target));
        }
    }
}

#[derive(Clone)]
enum Action {
    Transport(SystemMediaTransportCommand),
    Toggle,
    Seek,
}

struct Native {
    runtime: Weak<Runtime>,
    targets: Vec<Target>,
    token: Option<PublishToken>,
    version: Option<u64>,
    artwork_bytes: Option<Vec<u8>>,
    artwork: Option<Retained<MPMediaItemArtwork>>,
}

thread_local! {
    static NATIVE: RefCell<Option<Native>> = const { RefCell::new(None) };
}

struct NativeGuard {
    publication_task: tokio::task::JoinHandle<()>,
    _audio: lianyin_media::ios::SessionObservers,
    visibility_observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    _main_thread: PhantomData<Rc<()>>,
}

impl Drop for NativeGuard {
    fn drop(&mut self) {
        self.publication_task.abort();
        unsafe {
            for observer in &self.visibility_observers {
                NSNotificationCenter::defaultCenter().removeObserver(AsRef::<AnyObject>::as_ref(&**observer));
            }
        }
        NATIVE.with_borrow_mut(|native| {
            native.take();
        });
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.targets.clear();
        // SAFETY: teardown is main-thread-only, after our command targets were released.
        unsafe {
            MPNowPlayingInfoCenter::defaultCenter().setNowPlayingInfo(None);
        }
    }
}

pub(super) fn install(world: &mut bevy::prelude::World, runtime: Arc<Runtime>) {
    let _main = MainThreadMarker::new().expect("iOS media installation must run on the main thread");
    let mut updates = runtime.subscribe();
    NATIVE.with_borrow_mut(|native| {
        *native = Some(Native {
            runtime: Arc::downgrade(&runtime),
            targets: Vec::new(),
            token: None,
            version: None,
            artwork_bytes: None,
            artwork: None,
        });
        native.as_mut().unwrap().publish(updates.borrow_and_update().clone());
    });
    let weak = Arc::downgrade(&runtime);
    let publication_task = runtime.rt.spawn(super::runtime::dispatch_publications(
        updates,
        move |mut updates, done| {
            let weak = weak.clone();
            dispatch2::DispatchQueue::main().exec_async(move || {
                let publication = updates.borrow_and_update().clone();
                NATIVE.with_borrow_mut(|native| {
                    if let Some(native) = native.as_mut()
                        && Weak::ptr_eq(&native.runtime, &weak)
                    {
                        native.publish(publication);
                    }
                });
                let _ = done.send(updates);
            });
        },
    ));
    let weak = Arc::downgrade(&runtime);
    let audio = lianyin_media::ios::SessionObservers::new(Arc::new(move |event| {
        if let Some(runtime) = weak.upgrade() {
            runtime.audio_event(event);
        }
    }));
    let weak = Arc::downgrade(&runtime);
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        crate::application_visibility::set_ios_visible(true);
        if let Some(runtime) = weak.upgrade() {
            runtime.audio_foreground();
        }
    });
    let foreground = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(UIApplicationDidBecomeActiveNotification),
            None,
            None,
            &block,
        )
    };
    let background_block = RcBlock::new(move |_: NonNull<NSNotification>| {
        crate::application_visibility::set_ios_visible(false);
    });
    let background = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(UIApplicationDidEnterBackgroundNotification),
            None,
            None,
            &background_block,
        )
    };
    crate::application_visibility::set_ios_visible(
        unsafe { UIApplication::sharedApplication(_main).applicationState() } == UIApplicationState::Active,
    );
    world.insert_non_send(NativeGuard {
        publication_task,
        _audio: audio,
        visibility_observers: vec![foreground, background],
        _main_thread: PhantomData,
    });
}

impl Native {
    fn bind(&mut self, command: Retained<MPRemoteCommand>, token: PublishToken, action: Action) {
        let runtime = self.runtime.clone();
        let handler = RcBlock::new(move |event: NonNull<MPRemoteCommandEvent>| {
            let Some(runtime) = runtime.upgrade() else {
                return MPRemoteCommandHandlerStatus::CommandFailed;
            };
            let command = match &action {
                Action::Transport(command) => command.clone(),
                Action::Toggle => runtime.toggle_command(),
                Action::Seek => {
                    // SAFETY: MediaPlayer invokes the handler with a valid event for this call.
                    let event = unsafe { event.as_ref() };
                    let Some(position) = event.downcast_ref::<MPChangePlaybackPositionCommandEvent>() else {
                        return MPRemoteCommandHandlerStatus::CommandFailed;
                    };
                    let seconds = unsafe { position.positionTime() };
                    if !seconds.is_finite() || seconds < 0.0 {
                        return MPRemoteCommandHandlerStatus::CommandFailed;
                    }
                    SystemMediaTransportCommand::SeekTo {
                        position_ms: (seconds * 1000.0) as u64,
                        entry: token.entry.clone(),
                    }
                }
            };
            if runtime.submit_command(token.clone(), command) {
                MPRemoteCommandHandlerStatus::Success
            } else {
                MPRemoteCommandHandlerStatus::NoActionableNowPlayingItem
            }
        });
        // SAFETY: block signature matches the framework; the returned token owns its copied block.
        unsafe {
            command.setEnabled(token_available(&self.token));
            let target = command.addTargetWithHandler(&handler);
            self.targets.push(Target { command, target });
        }
    }

    fn replace_targets(&mut self, token: PublishToken) {
        self.targets.clear();
        self.token = Some(token.clone());
        // SAFETY: command center is the process singleton and all registration is on the main thread.
        unsafe {
            let center = MPRemoteCommandCenter::sharedCommandCenter();
            for (command, action) in [
                (
                    center.playCommand(),
                    Action::Transport(SystemMediaTransportCommand::Play),
                ),
                (
                    center.pauseCommand(),
                    Action::Transport(SystemMediaTransportCommand::Pause),
                ),
                (
                    center.stopCommand(),
                    Action::Transport(SystemMediaTransportCommand::Stop),
                ),
                (
                    center.nextTrackCommand(),
                    Action::Transport(SystemMediaTransportCommand::Next),
                ),
                (
                    center.previousTrackCommand(),
                    Action::Transport(SystemMediaTransportCommand::Previous),
                ),
                (center.togglePlayPauseCommand(), Action::Toggle),
                (center.changePlaybackPositionCommand().into_super(), Action::Seek),
            ] {
                self.bind(command, token.clone(), action);
            }
        }
    }

    fn publish(&mut self, publication: Publication) {
        if self.token.as_ref() != Some(&publication.token) {
            self.version = None;
            self.artwork = None;
            self.artwork_bytes = None;
            self.replace_targets(publication.token);
        }
        // SAFETY: each dictionary contains the documented value classes for its keys.
        unsafe {
            let center = MPNowPlayingInfoCenter::defaultCenter();
            let Some(snapshot) = publication.snapshot else {
                self.version = None;
                self.artwork = None;
                self.artwork_bytes = None;
                center.setNowPlayingInfo(None);
                return;
            };
            if self.version.is_some_and(|version| version >= snapshot.version) {
                return;
            }
            self.version = Some(snapshot.version);
            if self.artwork_bytes != snapshot.artwork_bytes {
                self.artwork = snapshot.artwork_bytes.as_deref().and_then(make_artwork);
                self.artwork_bytes = snapshot.artwork_bytes;
            }
            let mut keys = vec![
                MPMediaItemPropertyTitle,
                MPMediaItemPropertyArtist,
                MPMediaItemPropertyAlbumTitle,
                MPMediaItemPropertyPlaybackDuration,
                MPNowPlayingInfoPropertyElapsedPlaybackTime,
                MPNowPlayingInfoPropertyPlaybackRate,
            ];
            let mut values: Vec<Retained<AnyObject>> = vec![
                NSString::from_str(snapshot.title.as_deref().unwrap_or_default())
                    .into_super()
                    .into_super(),
                NSString::from_str(snapshot.artist.as_deref().unwrap_or_default())
                    .into_super()
                    .into_super(),
                NSString::from_str(snapshot.album.as_deref().unwrap_or_default())
                    .into_super()
                    .into_super(),
                NSNumber::numberWithDouble(snapshot.duration_ms.unwrap_or(0) as f64 / 1000.0)
                    .into_super()
                    .into_super()
                    .into_super(),
                NSNumber::numberWithDouble(snapshot.position_ms.unwrap_or(0) as f64 / 1000.0)
                    .into_super()
                    .into_super()
                    .into_super(),
                NSNumber::numberWithDouble(if snapshot.is_playing == Some(true) && !snapshot.waiting_for_playback {
                    1.0
                } else {
                    0.0
                })
                .into_super()
                .into_super()
                .into_super(),
            ];
            if let Some(artwork) = self.artwork.as_ref() {
                keys.push(MPMediaItemPropertyArtwork);
                values.push(artwork.clone().into_super().into_super());
            }
            center.setNowPlayingInfo(Some(&NSDictionary::from_retained_objects(&keys, &values)));
        }
    }
}

fn token_available(token: &Option<PublishToken>) -> bool {
    token
        .as_ref()
        .is_some_and(|token| token.authority_revision > 0 && token.guard.is_some())
}

fn make_artwork(bytes: &[u8]) -> Option<Retained<MPMediaItemArtwork>> {
    let image = UIImage::imageWithData(&NSData::with_bytes(bytes))?;
    // objc2-media-player 0.3.2 only generates the NSImage/macOS signature for
    // this selector. This iOS shim uses its UIImage block ABI (available since iOS 10).
    // The copied block retains the image for every system artwork request.
    unsafe {
        let size = image.size();
        let request = RcBlock::new(move |_size: NSSize| NonNull::from(&*image));
        Some(msg_send![MPMediaItemArtwork::alloc(), initWithBoundsSize: size, requestHandler: &*request])
    }
}
