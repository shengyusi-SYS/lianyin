#[cfg(any(test, target_os = "android"))]
#[path = "plugin/android_media/events.rs"]
pub(crate) mod android_audio_events;
#[cfg(any(target_os = "android", test))]
pub(crate) mod android_ime;
#[cfg(target_os = "android")]
pub mod android_media;
pub mod android_system_bars;
pub mod async_task;
pub(crate) mod back_navigation;
pub mod debug;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod desktop_media;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) mod desktop_wake;
pub mod display_mode;
pub mod font_manager;
pub mod frame_rate_limit;
pub mod haptic;
#[cfg(any(target_os = "ios", test))]
pub(crate) mod ios_files;
#[cfg(any(target_os = "ios", test))]
pub(crate) mod ios_media;
pub mod open_files;
#[cfg(any(
    test,
    target_os = "android",
    target_os = "linux",
    target_os = "windows",
    target_os = "macos"
))]
pub(crate) mod platform_back;
#[cfg(feature = "perf-probe")]
pub(crate) mod runtime_profile;
pub mod safe_area;
#[cfg(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios"
))]
pub(crate) mod schedule_execution;
pub mod svg_icon;
pub mod system_media;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) mod terminal_exit;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod tray;
pub mod ui_redraw_burst;
pub(crate) mod ui_scale;
pub(crate) mod ui_update;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod window_icon;
pub mod window_power;

pub use async_task::AsyncTask;
pub use async_task::DeferredTask;

pub(crate) mod update_check;

#[cfg(target_os = "ios")]
pub(crate) mod ios;
