pub(crate) mod descriptor;
pub(crate) mod error;
pub(crate) mod provider;

#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(any(target_os = "macos", all(test, unix)))]
#[cfg_attr(
    not(target_os = "macos"),
    expect(dead_code, reason = "异平台单测仅使用配置与路径转换")
)]
pub(crate) mod macos;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(
    not(target_os = "windows"),
    expect(dead_code, reason = "异平台单测仅使用配置与路径转换")
)]
pub(crate) mod windows;
