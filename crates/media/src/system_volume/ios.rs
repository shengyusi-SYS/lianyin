use super::VolumeControl;
use anyhow::{Result, bail};

pub struct IosVolumeController {
    device_id: String,
}

impl IosVolumeController {
    pub fn new(device_id: &str) -> Result<Self> {
        Ok(Self {
            device_id: device_id.to_owned(),
        })
    }
}

impl VolumeControl for IosVolumeController {
    fn get_master_volume(&self) -> Result<f32> {
        crate::ios::output_volume()
    }

    fn set_master_volume(&self, _level: f32) -> Result<()> {
        bail!("iOS system volume is controlled by the user")
    }

    fn is_muted(&self) -> Result<bool> {
        Ok(self.get_master_volume()? < 0.01)
    }

    fn set_mute(&self, _mute: bool) -> Result<()> {
        bail!("iOS system mute is controlled by the user")
    }

    fn device_id(&self) -> &str {
        &self.device_id
    }
    fn native_device_id(&self) -> &str {
        "default"
    }
}
