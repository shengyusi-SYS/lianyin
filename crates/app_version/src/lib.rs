//! Product version from the application manifest, independent of crate and IPC versions.
pub const APP_VERSION: &str = env!("LIANYIN_APP_VERSION");
pub const LOCAL_PREVIEW_VERSION: &str = concat!(env!("LIANYIN_APP_VERSION"), " (local preview)");
