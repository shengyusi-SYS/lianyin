use bevy::prelude::Component;
use lianyin_share::{
    pairing_target::PairingTarget,
    structs::invoke::{FindDeviceInvoke, FindDeviceTarget},
};
use uuid::Uuid;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "android")]
pub(crate) use android::copy_to_clipboard;
#[cfg(target_os = "android")]
pub(super) use android::scan;
#[cfg(target_os = "ios")]
pub(super) use ios::{copy_to_clipboard, scan};

#[cfg(any(test, target_os = "android", target_os = "ios"))]
#[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
pub(super) enum ScanOutcome {
    Text(String),
    Cancelled,
    PermissionDenied,
    Unavailable,
}

#[derive(Component, Default)]
pub(super) struct PairingDraft {
    scanned_address: Option<PairingTarget>,
    submitted_value: Option<String>,
    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    scan_generation: u64,
    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    scanning: bool,
    pub(super) operation_id: Option<Uuid>,
}

impl PairingDraft {
    fn pairing_target(&self, value: &str) -> Option<PairingTarget> {
        if let Some(target) = self.scanned_address {
            if target
                .direct_address
                .is_some_and(|address| value == address.to_string())
            {
                return Some(target);
            }
        }
        let id = PairingTarget::parse_device_id(value).ok()?;
        Some(PairingTarget {
            endpoint_id: id,
            direct_address: None,
        })
    }

    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    pub(super) fn begin_scan(&mut self) -> Option<u64> {
        if self.scanning || self.operation_id.is_some() {
            return None;
        }
        self.scan_generation = self.scan_generation.wrapping_add(1);
        self.scanning = true;
        Some(self.scan_generation)
    }

    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    pub(super) fn is_current_scan(&self, generation: u64) -> bool {
        self.scanning && generation == self.scan_generation
    }

    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    pub(super) fn end_scan(&mut self, generation: u64) -> bool {
        if !self.is_current_scan(generation) {
            return false;
        }
        self.scanning = false;
        true
    }

    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    pub(super) fn complete_scan(&mut self, generation: u64, text: &str) -> Option<String> {
        if !self.end_scan(generation) {
            return None;
        }
        let target = PairingTarget::parse_qr(text).ok()?;
        if let Some(address) = target.direct_address {
            self.scanned_address = Some(target);
            Some(address.to_string())
        } else {
            self.scanned_address = None;
            Some(target.endpoint_id.to_string())
        }
    }

    pub(super) fn edit_address(&mut self, value: &str) -> bool {
        if self
            .scanned_address
            .and_then(|target| target.direct_address)
            .is_some_and(|address| value != address.to_string())
        {
            self.scanned_address = None;
        }
        // Native text edits also report cursor movement. Only clear an error after a value change.
        let clear_feedback = self.operation_id.is_none()
            && self
                .submitted_value
                .as_deref()
                .is_some_and(|submitted| submitted != value);
        if clear_feedback {
            self.submitted_value = None;
        }
        clear_feedback
    }

    pub(super) fn begin_submit(&mut self, value: &str) -> anyhow::Result<Option<FindDeviceInvoke>> {
        #[cfg(any(test, target_os = "android", target_os = "ios"))]
        if self.scanning {
            return Ok(None);
        }
        if self.operation_id.is_some() {
            return Ok(None);
        }
        self.edit_address(value);
        self.submitted_value = Some(value.to_owned());
        let target = match self.pairing_target(value) {
            Some(target) => FindDeviceTarget::Endpoint {
                endpoint_id: target.endpoint_id.to_string(),
                direct_address: target.direct_address,
            },
            None => FindDeviceTarget::Address(lianyin_share::user_text::normalize_direct_address(value)?),
        };
        let operation_id = Uuid::new_v4();
        self.operation_id = Some(operation_id);
        Ok(Some(FindDeviceInvoke { operation_id, target }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICE_ID: &str = "66cd608b928b88e50e0efeaa33faf1c43cefe07294b0b87e9fe0aba6a3cf7633";

    #[test]
    fn pairing_dialog_stale_or_invalid_scan_preserves_the_current_draft() {
        let mut draft = PairingDraft::default();
        let first = draft.begin_scan().unwrap();
        assert!(draft.end_scan(first));
        let current = draft.begin_scan().unwrap();
        let code = format!("LIANYIN-PAIR-1:{DEVICE_ID}");
        assert_eq!(draft.complete_scan(first, &code), None);
        assert!(draft.begin_scan().is_none());
        assert_eq!(draft.complete_scan(current, "invalid QR code"), None);
        assert!(draft.begin_scan().is_some());
    }

    #[test]
    fn pairing_dialog_scanned_address_keeps_identity_until_edited() {
        let mut draft = PairingDraft::default();
        let generation = draft.begin_scan().unwrap();
        let code = format!("LIANYIN-PAIR-1:{DEVICE_ID}@192.0.2.8:12121");
        let address = draft.complete_scan(generation, &code).unwrap();
        assert_eq!(address, "192.0.2.8:12121");
        let request = draft.begin_submit(&address).unwrap().unwrap();
        let FindDeviceTarget::Endpoint {
            endpoint_id,
            direct_address,
        } = request.target
        else {
            panic!("a scanned address retains its expected device ID");
        };
        assert_eq!(endpoint_id, DEVICE_ID);
        assert_eq!(direct_address, Some("192.0.2.8:12121".parse().unwrap()));
        assert!(draft.begin_submit(&address).unwrap().is_none());

        draft.operation_id = None;
        draft.edit_address("192.0.2.9:12121");
        let request = draft.begin_submit(&address).unwrap().unwrap();
        assert!(matches!(request.target, FindDeviceTarget::Address(value) if value == address));
    }
}
