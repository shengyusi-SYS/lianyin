use super::VolumeControl;
use anyhow::{Context, Result};
use std::{marker::PhantomData, ptr, rc::Rc};
use tracing::trace;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::PCWSTR;

/// COM 初始化属于当前线程，不能随可跨线程的音量控制器移动。
struct ComApartment {
    owned: bool,
    _thread_bound: PhantomData<Rc<()>>,
}

impl ComApartment {
    fn enter() -> Result<Self> {
        // SAFETY: guard 限于当前线程，仅平衡本次成功的初始化。
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result != RPC_E_CHANGED_MODE {
            result.ok().context("initialize COM for system volume")?;
        }
        Ok(Self {
            // S_FALSE 同样增加计数；CHANGED_MODE 则借用已有 apartment。
            owned: result.is_ok(),
            _thread_bound: PhantomData,
        })
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: guard 不可 Send/Sync，局部 COM 接口先于它释放。
            unsafe { CoUninitialize() };
        }
    }
}

/// 接口只用于本次同步操作，不存入可跨线程的控制器。
fn with_endpoint<T>(
    native_device_id: Option<&str>,
    operation: impl FnOnce(&IMMDevice, &IAudioEndpointVolume) -> Result<T>,
) -> Result<T> {
    let _apartment = ComApartment::enter()?;
    // SAFETY: 当前线程已初始化 COM；局部接口在成功及错误路径均先于 guard 析构。
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("create audio device enumerator")?;
        let device: IMMDevice = if let Some(id) = native_device_id {
            let wide_id: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
            enumerator.GetDevice(PCWSTR(wide_id.as_ptr()))
        } else {
            enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)
        }
        .context("resolve system volume device")?;
        let endpoint: IAudioEndpointVolume = device
            .Activate(CLSCTX_ALL, None)
            .context("activate system volume endpoint")?;
        operation(&device, &endpoint)
    }
}

pub struct WindowsVolumeController {
    /// cpal 格式的设备 ID
    device_id: String,
    /// 保留调用方使用的原生 ID（未指定时为 default）。
    native_device_id: String,
    /// 固定构造时的端点，避免默认设备切换使已有控制器转向另一个设备。
    endpoint_device_id: String,
}

impl WindowsVolumeController {
    pub fn new(cpal_device_id: &str, native_device_id: Option<&str>) -> Result<Self> {
        let endpoint_device_id = with_endpoint(native_device_id, |device, _| {
            if let Some(id) = native_device_id {
                return Ok(id.to_owned());
            }
            // SAFETY: GetId 返回 COM 分配的字符串；转换成功或失败都先释放再返回。
            unsafe {
                let id = device.GetId().context("get default audio endpoint ID")?;
                let result = id.to_string();
                CoTaskMemFree(Some(id.0.cast()));
                result.context("decode default audio endpoint ID")
            }
        })?;
        Ok(Self {
            device_id: cpal_device_id.to_owned(),
            native_device_id: native_device_id.unwrap_or("default").to_owned(),
            endpoint_device_id,
        })
    }
}

impl VolumeControl for WindowsVolumeController {
    fn get_master_volume(&self) -> Result<f32> {
        with_endpoint(Some(&self.endpoint_device_id), |_, endpoint| {
            // SAFETY: endpoint 仅在当前已初始化 COM 的同步作用域使用。
            let level = unsafe { endpoint.GetMasterVolumeLevelScalar() }.context("read system volume")?;
            trace!(volume = %level, "get_master_volume");
            Ok(level)
        })
    }

    fn set_master_volume(&self, level: f32) -> Result<()> {
        with_endpoint(Some(&self.endpoint_device_id), |_, endpoint| {
            // SAFETY: endpoint 属于当前作用域；无事件上下文。
            unsafe { endpoint.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), ptr::null()) }
                .context("set system volume")
        })
    }

    fn is_muted(&self) -> Result<bool> {
        with_endpoint(Some(&self.endpoint_device_id), |_, endpoint| {
            // SAFETY: endpoint 属于当前作用域。
            Ok(unsafe { endpoint.GetMute() }.context("read system mute")?.as_bool())
        })
    }

    fn set_mute(&self, mute: bool) -> Result<()> {
        with_endpoint(Some(&self.endpoint_device_id), |_, endpoint| {
            // SAFETY: endpoint 属于当前作用域；无事件上下文。
            unsafe { endpoint.SetMute(mute, ptr::null()) }.context("set system mute")
        })
    }

    fn device_id(&self) -> &str {
        &self.device_id
    }

    fn native_device_id(&self) -> &str {
        &self.native_device_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::CO_E_NOTINITIALIZED;
    use windows::Win32::System::Com::{
        APTTYPE, APTTYPE_MAINSTA, APTTYPE_MTA, APTTYPE_STA, APTTYPEQUALIFIER, COINIT_APARTMENTTHREADED,
        CoGetApartmentType,
    };

    // Windows 默认快反馈：仅使用独立线程的 COM 状态，不枚举或打开音频设备。
    fn apartment_type() -> windows::core::Result<APTTYPE> {
        let mut kind = APTTYPE::default();
        let mut qualifier = APTTYPEQUALIFIER::default();
        unsafe { CoGetApartmentType(&mut kind, &mut qualifier)? };
        Ok(kind)
    }

    #[test]
    fn com_scope_balances_success_and_nested_initialization() {
        std::thread::spawn(|| {
            assert_eq!(apartment_type().unwrap_err().code(), CO_E_NOTINITIALIZED);
            let outer = ComApartment::enter().unwrap();
            {
                let _inner = ComApartment::enter().unwrap();
                assert_eq!(apartment_type().unwrap(), APTTYPE_MTA);
            }
            assert_eq!(apartment_type().unwrap(), APTTYPE_MTA);
            drop(outer);
            assert_eq!(apartment_type().unwrap_err().code(), CO_E_NOTINITIALIZED);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn com_scope_preserves_existing_sta() {
        std::thread::spawn(|| {
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok().unwrap();
            {
                let _borrowed = ComApartment::enter().unwrap();
                assert!(matches!(apartment_type().unwrap(), APTTYPE_STA | APTTYPE_MAINSTA));
            }
            assert!(matches!(apartment_type().unwrap(), APTTYPE_STA | APTTYPE_MAINSTA));
            unsafe { CoUninitialize() };
            assert_eq!(apartment_type().unwrap_err().code(), CO_E_NOTINITIALIZED);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn com_scope_balances_early_error() {
        fn failing_operation() -> Result<()> {
            let _apartment = ComApartment::enter()?;
            anyhow::bail!("operation failed after COM initialization")
        }
        std::thread::spawn(|| {
            assert!(failing_operation().is_err());
            assert_eq!(apartment_type().unwrap_err().code(), CO_E_NOTINITIALIZED);
        })
        .join()
        .unwrap();
    }
}
