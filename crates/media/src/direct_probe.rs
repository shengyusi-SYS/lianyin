use cpal::{self, DeviceDescription, InterfaceType};

/// 保守判断设备是否适合暴露为 direct-capable。
///
/// 这里仅表达"这是不是一个真实的、可直接寻址的输出硬件端点"，
/// 不承诺当前播放链路已经实现 direct 输出。
pub fn probe_direct_capable(
    description: &DeviceDescription,
    default_output_config: Option<&cpal::SupportedStreamConfig>,
) -> bool {
    if default_output_config.is_none() || !description.supports_output() {
        return false;
    }

    if matches!(
        description.interface_type(),
        InterfaceType::Virtual | InterfaceType::Aggregate | InterfaceType::Network
    ) {
        return false;
    }

    #[cfg(target_os = "android")]
    {
        return matches!(
            description.interface_type(),
            InterfaceType::BuiltIn
                | InterfaceType::Usb
                | InterfaceType::Bluetooth
                | InterfaceType::Line
                | InterfaceType::Hdmi
                | InterfaceType::DisplayPort
        ) || matches!(
            (description.interface_type(), description.device_type()),
            (InterfaceType::Unknown, cpal::DeviceType::Speaker)
                | (InterfaceType::Unknown, cpal::DeviceType::Headphones)
                | (InterfaceType::Unknown, cpal::DeviceType::Headset)
                | (InterfaceType::Unknown, cpal::DeviceType::Dock)
                | (InterfaceType::Unknown, cpal::DeviceType::HearingAid)
        );
    }

    #[cfg(not(target_os = "android"))]
    {
        matches!(
            description.interface_type(),
            InterfaceType::BuiltIn
                | InterfaceType::Usb
                | InterfaceType::Bluetooth
                | InterfaceType::Pci
                | InterfaceType::FireWire
                | InterfaceType::Thunderbolt
                | InterfaceType::Hdmi
                | InterfaceType::Line
                | InterfaceType::Spdif
                | InterfaceType::DisplayPort
        )
    }
}

#[cfg(test)]
mod tests {
    use cpal::{
        DeviceDescriptionBuilder, DeviceDirection, DeviceType, InterfaceType, SampleFormat, SupportedBufferSize,
        SupportedStreamConfig,
    };

    use super::probe_direct_capable;

    fn sample_output_config() -> SupportedStreamConfig {
        SupportedStreamConfig::new(2, 48_000, SupportedBufferSize::Unknown, SampleFormat::F32)
    }

    #[test]
    fn virtual_interface_is_not_direct_capable() {
        let description = DeviceDescriptionBuilder::new("Virtual Output")
            .direction(DeviceDirection::Output)
            .interface_type(InterfaceType::Virtual)
            .build();

        assert!(!probe_direct_capable(&description, Some(&sample_output_config())));
    }

    #[test]
    fn physical_output_with_config_is_direct_capable_on_desktop() {
        let description = DeviceDescriptionBuilder::new("Desk Speakers")
            .direction(DeviceDirection::Output)
            .interface_type(InterfaceType::Usb)
            .build();

        assert!(probe_direct_capable(&description, Some(&sample_output_config())));
    }

    #[test]
    fn unknown_interface_is_rejected_on_desktop() {
        let description = DeviceDescriptionBuilder::new("Unknown Output")
            .direction(DeviceDirection::Output)
            .interface_type(InterfaceType::Unknown)
            .device_type(DeviceType::Unknown)
            .build();

        #[cfg(target_os = "android")]
        assert!(!probe_direct_capable(&description, Some(&sample_output_config())));

        #[cfg(not(target_os = "android"))]
        assert!(!probe_direct_capable(&description, Some(&sample_output_config())));
    }

    #[test]
    fn android_unknown_headphones_still_count_as_physical_output() {
        let description = DeviceDescriptionBuilder::new("Wired Headphones")
            .direction(DeviceDirection::Output)
            .interface_type(InterfaceType::Unknown)
            .device_type(DeviceType::Headphones)
            .build();

        #[cfg(target_os = "android")]
        assert!(probe_direct_capable(&description, Some(&sample_output_config())));

        #[cfg(not(target_os = "android"))]
        assert!(!probe_direct_capable(&description, Some(&sample_output_config())));
    }

    #[test]
    fn missing_output_config_is_not_direct_capable() {
        let description = DeviceDescriptionBuilder::new("Built-in Output")
            .direction(DeviceDirection::Output)
            .interface_type(InterfaceType::BuiltIn)
            .build();

        assert!(!probe_direct_capable(&description, None));
    }
}
