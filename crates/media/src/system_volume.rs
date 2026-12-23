//! 跨平台系统音量控制模块
//!
//! 支持的平台：
//! - Windows (Core Audio API)
//! - macOS (CoreAudio)
//! - Linux (PulseAudio/ALSA)
//! - Android (AudioManager via JNI)
//! - iOS (AVAudioSession)
//!
//! ## 与 cpal 集成
//!
//! 本模块支持直接使用 cpal 库的设备 ID 格式：
//! - Windows: `wasapi:{0.0.0.00000000}.{guid}` 或 `{0.0.0.00000000}.{guid}`
//! - macOS: 数字格式的 AudioObjectID
//! - Linux: PulseAudio sink 名称
//! - Android: 使用默认设备
//! - iOS: 使用默认设备

use anyhow::Result;

#[cfg(target_os = "android")]
pub mod android;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

/// 音量控制接口
pub trait VolumeControl: Send + Sync {
    /// 获取主音量 (0.0 - 1.0)
    fn get_master_volume(&self) -> Result<f32>;

    /// 设置主音量 (0.0 - 1.0)
    fn set_master_volume(&self, level: f32) -> Result<()>;

    /// 获取静音状态
    fn is_muted(&self) -> Result<bool>;

    /// 设置静音
    fn set_mute(&self, mute: bool) -> Result<()>;

    /// 获取原始设备 ID (cpal 格式)
    fn device_id(&self) -> &str;

    /// 获取平台特定的设备 ID
    fn native_device_id(&self) -> &str;
}

/// 从 cpal 设备 ID 解析平台特定的设备 ID
///
/// # 各平台格式：
/// - Windows WASAPI: `wasapi:{0.0.0.00000000}.{guid}` -> `{0.0.0.00000000}.{guid}`
/// - macOS CoreAudio: `coreaudio:42` -> `42`
/// - Linux PulseAudio: `pulse:alsa_output.pci-0000_00_1f.3.analog-stereo` -> `alsa_output.pci-0000_00_1f.3.analog-stereo`
/// - Linux ALSA: `alsa:hw:0,0` -> `hw:0,0`
/// - Android: 直接使用或返回 None
/// - iOS: 直接使用或返回 None
pub fn parse_cpal_device_id(cpal_id: &str) -> Option<String> {
    // Windows WASAPI 格式: wasapi:{0.0.0.00000000}.{guid}
    if let Some(id) = cpal_id.strip_prefix("wasapi:") {
        return Some(id.to_string());
    }

    // macOS CoreAudio 格式: coreaudio:42
    if let Some(id) = cpal_id.strip_prefix("coreaudio:") {
        return Some(id.to_string());
    }

    // Linux PulseAudio 格式: pulse:sink_name
    if let Some(id) = cpal_id.strip_prefix("pulse:") {
        return Some(id.to_string());
    }

    // Linux ALSA 格式: alsa:hw:0,0
    if let Some(id) = cpal_id.strip_prefix("alsa:") {
        return Some(id.to_string());
    }

    // 如果没有前缀，可能已经是原生格式
    // 检查是否是 Windows 设备 ID 格式 (包含 GUID)
    if cpal_id.contains(".{") && cpal_id.contains("}") {
        return Some(cpal_id.to_string());
    }

    // 其他情况返回 None，使用默认设备
    None
}

/// 创建平台特定的音量控制器
///
/// # Arguments
/// * `cpal_device_id` - cpal 库的设备 ID，如果为 None 则使用默认设备
///
/// # 支持的设备 ID 格式
/// - Windows: `wasapi:{0.0.0.00000000}.{guid}` 或直接使用 Windows 设备 ID
/// - macOS: `coreaudio:42` 或直接使用 AudioObjectID
/// - Linux: `pulse:sink_name` 或 `alsa:hw:0,0`
/// - Android/iOS: 忽略设备 ID，使用默认设备
pub fn create_volume_controller(cpal_device_id: Option<&str>) -> Result<Box<dyn VolumeControl>> {
    let native_id = cpal_device_id.and_then(parse_cpal_device_id);

    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::WindowsVolumeController::new(
            cpal_device_id.unwrap_or("default"),
            native_id.as_deref(),
        )?))
    }

    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacOsVolumeController::new(
            cpal_device_id.unwrap_or("default"),
            native_id.as_deref(),
        )?))
    }

    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::LinuxVolumeController::new(
            cpal_device_id.unwrap_or("default"),
            native_id.as_deref(),
        )?))
    }

    #[cfg(target_os = "android")]
    {
        Ok(Box::new(android::AndroidVolumeController::new(
            cpal_device_id.unwrap_or("default"),
        )?))
    }

    #[cfg(target_os = "ios")]
    {
        Ok(Box::new(ios::IosVolumeController::new(
            cpal_device_id.unwrap_or("default"),
        )?))
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        Err(anyhow::anyhow!("Unsupported platform for volume control"))
    }
}

/// 获取默认设备的主音量
pub fn get_default_volume() -> Result<f32> {
    let controller = create_volume_controller(None)?;
    controller.get_master_volume()
}

/// 设置默认设备的主音量
pub fn set_default_volume(level: f32) -> Result<()> {
    let controller = create_volume_controller(None)?;
    controller.set_master_volume(level)
}

/// 获取指定设备的音量 (使用 cpal 设备 ID)
pub fn get_device_volume(cpal_device_id: &str) -> Result<f32> {
    let controller = create_volume_controller(Some(cpal_device_id))?;
    controller.get_master_volume()
}

/// 设置指定设备的音量 (使用 cpal 设备 ID)
pub fn set_device_volume(cpal_device_id: &str, level: f32) -> Result<()> {
    let controller = create_volume_controller(Some(cpal_device_id))?;
    controller.set_master_volume(level)
}

#[cfg(test)]
mod tests {

    #[test]
    #[cfg(target_os = "windows")]
    fn test_windows_volume_controller() {
        let controller = super::create_volume_controller(None).expect("Failed to create controller");

        // 获取当前音量
        let volume = controller.get_master_volume().expect("Failed to get volume");
        println!("Current volume: {:.2}%", volume * 100.0);
        assert!(volume >= 0.0 && volume <= 1.0);

        // 测试静音状态
        let muted = controller.is_muted().expect("Failed to get mute state");
        println!("Is muted: {}", muted);
    }

    #[test]
    fn test_volume_clamp() {
        // 测试音量值的边界
        let level = 1.5f32;
        let clamped = level.clamp(0.0, 1.0);
        assert_eq!(clamped, 1.0);

        let level = -0.5f32;
        let clamped = level.clamp(0.0, 1.0);
        assert_eq!(clamped, 0.0);
    }
}
