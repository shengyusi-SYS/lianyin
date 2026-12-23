#[cfg(any(target_os = "android", test))]
pub(crate) mod android;
#[cfg(any(target_os = "android", target_os = "ios", test))]
pub(crate) mod authority;
pub mod dispatch;
pub(crate) mod projection;
pub(crate) mod publish_token;
pub mod types;

pub use dispatch::dispatch_guarded_system_media_command;
pub use dispatch::{DispatchOutcome, dispatch_system_media_command};
#[cfg(target_os = "windows")]
pub use types::{DesktopMediaAcceptedTokenStore, MvpDesktopMediaCommandEnvelope, resolve_guarded_command};
pub use types::{
    DropReason, PositionContext, ResolvedSystemMediaAction, SystemMediaCommand, mapped_action_for_command,
    resolve_command,
};
