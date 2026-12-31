//! System selection/delivery is a platform concern; library ownership stays in Invoke.
mod copy;
#[cfg(target_os = "ios")]
mod document;
#[cfg(target_os = "ios")]
mod native;
#[cfg(target_os = "ios")]
pub(crate) use document::open_document;
#[cfg(target_os = "ios")]
pub(crate) use native::{import_audio, share_file};
