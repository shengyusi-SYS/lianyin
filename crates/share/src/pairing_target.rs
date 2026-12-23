use std::net::{IpAddr, SocketAddr};

use iroh::EndpointId;

const QR_PREFIX: &str = "LIANYIN-PAIR-1:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairingTarget {
    pub endpoint_id: EndpointId,
    pub direct_address: Option<SocketAddr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PairingTargetError {
    #[error("invalid pairing code")]
    InvalidCode,
    #[error("invalid endpoint ID")]
    InvalidEndpointId,
    #[error("invalid pairing address")]
    InvalidAddress,
}

impl PairingTarget {
    pub fn new(endpoint_id: EndpointId, direct_address: Option<SocketAddr>) -> Result<Self, PairingTargetError> {
        if direct_address.is_some_and(|address| !is_pairing_address(address)) {
            return Err(PairingTargetError::InvalidAddress);
        }
        Ok(Self {
            endpoint_id,
            direct_address,
        })
    }

    pub fn parse_device_id(text: &str) -> Result<EndpointId, PairingTargetError> {
        text.trim().parse().map_err(|_| PairingTargetError::InvalidEndpointId)
    }

    pub fn parse_qr(text: &str) -> Result<Self, PairingTargetError> {
        let payload = text
            .strip_prefix(QR_PREFIX)
            .filter(|payload| !payload.bytes().any(|byte| byte.is_ascii_whitespace()))
            .ok_or(PairingTargetError::InvalidCode)?;
        let (id, address) = match payload.split_once('@') {
            Some((id, address)) => (
                id,
                Some(address.parse().map_err(|_| PairingTargetError::InvalidAddress)?),
            ),
            None => (payload, None),
        };
        Self::new(Self::parse_device_id(id)?, address)
    }

    pub fn encode_qr(self) -> String {
        let endpoint_id = self.endpoint_id;
        match self.direct_address {
            Some(address) => format!("{QR_PREFIX}{endpoint_id}@{address}"),
            None => format!("{QR_PREFIX}{endpoint_id}"),
        }
    }
}

pub fn is_pairing_address(address: SocketAddr) -> bool {
    let ip = address.ip().to_canonical();
    if address.port() == 0
        || ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || matches!(ip, IpAddr::V4(ip) if ip.is_broadcast())
    {
        return false;
    }
    !matches!(address, SocketAddr::V6(address) if address.scope_id() != 0 || address.ip().is_unicast_link_local())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_target_address_qr_preserves_the_identity_and_one_socket() {
        let endpoint_id = iroh::SecretKey::from_bytes(&[19; 32]).public();
        assert_eq!(
            PairingTarget::parse_device_id(&format!(" {endpoint_id}\n")),
            Ok(endpoint_id)
        );
        for direct_address in [
            None,
            Some("192.0.2.8:12121".parse().unwrap()),
            Some("[2001:db8::8]:12121".parse().unwrap()),
        ] {
            let target = PairingTarget {
                endpoint_id,
                direct_address,
            };
            assert_eq!(PairingTarget::parse_qr(&target.encode_qr()), Ok(target));
        }
    }

    #[test]
    fn pairing_target_rejects_unknown_codes_and_unshareable_sockets() {
        let endpoint_id = iroh::SecretKey::from_bytes(&[20; 32]).public();
        assert_eq!(
            PairingTarget::parse_qr(&endpoint_id.to_string()),
            Err(PairingTargetError::InvalidCode)
        );
        assert_eq!(
            PairingTarget::parse_qr(&format!("LIANYIN-PAIR-2:{endpoint_id}")),
            Err(PairingTargetError::InvalidCode)
        );
        for direct_address in [
            "127.0.0.1:9",
            "0.0.0.0:9",
            "[::ffff:127.0.0.1]:9",
            "[fe80::1]:9",
            "224.0.0.1:9",
            "192.0.2.8:0",
        ] {
            let code = format!("{QR_PREFIX}{endpoint_id}@{direct_address}");
            assert_eq!(PairingTarget::parse_qr(&code), Err(PairingTargetError::InvalidAddress));
        }
    }
}
