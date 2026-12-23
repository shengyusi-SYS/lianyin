use super::VolumeControl;
use anyhow::Result;
use std::os::raw::c_void;

// CoreAudio 类型定义（保留 Apple API 命名风格）
#[allow(non_upper_case_globals)]
mod core_audio_consts {
    pub(super) type AudioObjectID = u32;
    pub(super) type AudioObjectPropertySelector = u32;
    pub(super) type AudioObjectPropertyScope = u32;
    pub(super) type AudioObjectPropertyElement = u32;

    pub(super) const kAudioHardwarePropertyDefaultOutputDevice: AudioObjectPropertySelector = 0x646F7574; // 'dout'
    pub(super) const kAudioDevicePropertyVolumeScalar: AudioObjectPropertySelector = 0x766F6C6D; // 'volm'
    pub(super) const kAudioDevicePropertyMute: AudioObjectPropertySelector = 0x6D757465; // 'mute'
    pub(super) const kAudioObjectPropertyScopeOutput: AudioObjectPropertyScope = 0x6F757470; // 'outp'
    pub(super) const kAudioObjectPropertyScopeGlobal: AudioObjectPropertyScope = 0x676C6F62; // 'glob'
    pub(super) const kAudioObjectPropertyElementMain: AudioObjectPropertyElement = 0;
    pub(super) const kAudioObjectSystemObject: AudioObjectID = 1;
}
use core_audio_consts::*;
type OSStatus = i32;

#[repr(C)]
struct AudioObjectPropertyAddress {
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
    element: AudioObjectPropertyElement,
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    unsafe fn AudioObjectGetPropertyData(
        object_id: AudioObjectID,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        data_size: *mut u32,
        data: *mut c_void,
    ) -> OSStatus;

    unsafe fn AudioObjectSetPropertyData(
        object_id: AudioObjectID,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        data_size: u32,
        data: *const c_void,
    ) -> OSStatus;
}

pub struct MacOsVolumeController {
    /// cpal 格式的设备 ID
    device_id: String,
    /// CoreAudio 格式的设备 ID
    native_device_id: String,
    audio_device_id: AudioObjectID,
}

impl MacOsVolumeController {
    /// 创建 macOS 音量控制器
    ///
    /// # Arguments
    /// * `cpal_device_id` - cpal 格式的设备 ID
    /// * `native_device_id` - CoreAudio 格式的设备 ID (AudioObjectID 字符串)
    pub fn new(cpal_device_id: &str, native_device_id: Option<&str>) -> Result<Self> {
        let audio_device_id = if let Some(id) = native_device_id {
            // 尝试解析为 AudioObjectID
            id.parse::<u32>()
                .unwrap_or_else(|_| Self::get_default_output_device().unwrap_or(0))
        } else {
            Self::get_default_output_device()?
        };

        let actual_native_id = native_device_id.unwrap_or(&audio_device_id.to_string()).to_string();

        Ok(Self {
            device_id: cpal_device_id.to_string(),
            native_device_id: actual_native_id,
            audio_device_id,
        })
    }

    fn get_default_output_device() -> Result<AudioObjectID> {
        let address = AudioObjectPropertyAddress {
            selector: kAudioHardwarePropertyDefaultOutputDevice,
            scope: kAudioObjectPropertyScopeGlobal,
            element: kAudioObjectPropertyElementMain,
        };

        let mut device_id: AudioObjectID = 0;
        let mut size = std::mem::size_of::<AudioObjectID>() as u32;

        let status = unsafe {
            AudioObjectGetPropertyData(
                kAudioObjectSystemObject,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                &mut device_id as *mut _ as *mut c_void,
            )
        };

        if status != 0 {
            return Err(anyhow::anyhow!("Failed to get default output device: {}", status));
        }

        Ok(device_id)
    }
}

impl VolumeControl for MacOsVolumeController {
    fn get_master_volume(&self) -> Result<f32> {
        let address = AudioObjectPropertyAddress {
            selector: kAudioDevicePropertyVolumeScalar,
            scope: kAudioObjectPropertyScopeOutput,
            element: kAudioObjectPropertyElementMain,
        };

        let mut volume: f32 = 0.0;
        let mut size = std::mem::size_of::<f32>() as u32;

        let status = unsafe {
            AudioObjectGetPropertyData(
                self.audio_device_id,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                &mut volume as *mut _ as *mut c_void,
            )
        };

        if status != 0 {
            return Err(anyhow::anyhow!("Failed to get volume: {}", status));
        }

        Ok(volume)
    }

    fn set_master_volume(&self, level: f32) -> Result<()> {
        let clamped = level.clamp(0.0, 1.0);
        let address = AudioObjectPropertyAddress {
            selector: kAudioDevicePropertyVolumeScalar,
            scope: kAudioObjectPropertyScopeOutput,
            element: kAudioObjectPropertyElementMain,
        };

        let size = std::mem::size_of::<f32>() as u32;

        let status = unsafe {
            AudioObjectSetPropertyData(
                self.audio_device_id,
                &address,
                0,
                std::ptr::null(),
                size,
                &clamped as *const _ as *const c_void,
            )
        };

        if status != 0 {
            return Err(anyhow::anyhow!("Failed to set volume: {}", status));
        }

        Ok(())
    }

    fn is_muted(&self) -> Result<bool> {
        let address = AudioObjectPropertyAddress {
            selector: kAudioDevicePropertyMute,
            scope: kAudioObjectPropertyScopeOutput,
            element: kAudioObjectPropertyElementMain,
        };

        let mut muted: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;

        let status = unsafe {
            AudioObjectGetPropertyData(
                self.audio_device_id,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                &mut muted as *mut _ as *mut c_void,
            )
        };

        if status != 0 {
            return Err(anyhow::anyhow!("Failed to get mute state: {}", status));
        }

        Ok(muted != 0)
    }

    fn set_mute(&self, mute: bool) -> Result<()> {
        let address = AudioObjectPropertyAddress {
            selector: kAudioDevicePropertyMute,
            scope: kAudioObjectPropertyScopeOutput,
            element: kAudioObjectPropertyElementMain,
        };

        let muted: u32 = if mute { 1 } else { 0 };
        let size = std::mem::size_of::<u32>() as u32;

        let status = unsafe {
            AudioObjectSetPropertyData(
                self.audio_device_id,
                &address,
                0,
                std::ptr::null(),
                size,
                &muted as *const _ as *const c_void,
            )
        };

        if status != 0 {
            return Err(anyhow::anyhow!("Failed to set mute state: {}", status));
        }

        Ok(())
    }

    fn device_id(&self) -> &str {
        &self.device_id
    }

    fn native_device_id(&self) -> &str {
        &self.native_device_id
    }
}
