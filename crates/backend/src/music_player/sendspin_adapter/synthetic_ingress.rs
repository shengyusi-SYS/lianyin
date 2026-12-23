use super::capacity::{
    BODY_HARD_BYTES, BODY_HARD_OBJECTS, CapacityAccounting, CapacityRejection, ReservationGuard, TRANSPORT_HARD_BYTES,
    TRANSPORT_HARD_OBJECTS,
};
#[cfg(any(test, feature = "sync-gate0-probe"))]
use super::capacity::{InFlightBodyCapacitySnapshot, TransportCapacitySnapshot};

pub(crate) struct SyntheticIngressOwner {
    transport: CapacityAccounting,
    body: CapacityAccounting,
}

impl Default for SyntheticIngressOwner {
    fn default() -> Self {
        Self {
            transport: CapacityAccounting::new(TRANSPORT_HARD_BYTES, TRANSPORT_HARD_OBJECTS),
            body: CapacityAccounting::new(BODY_HARD_BYTES, BODY_HARD_OBJECTS),
        }
    }
}

impl SyntheticIngressOwner {
    pub(crate) fn reserve_transport(&self, bytes: usize) -> Result<ReservationGuard, CapacityRejection> {
        self.transport.try_reserve(bytes)
    }

    pub(crate) fn reserve_body(&self, bytes: usize) -> Result<ReservationGuard, CapacityRejection> {
        self.body.try_reserve(bytes)
    }

    #[cfg(test)]
    pub(crate) fn receive_transport(&self, bytes: Vec<u8>) -> Result<TransportChunk, CapacityRejection> {
        let reservation = self.reserve_transport(bytes.len())?;
        Ok(TransportChunk {
            bytes,
            _reservation: reservation,
        })
    }

    #[cfg(test)]
    pub(crate) fn receive_body(&self, bytes: Vec<u8>) -> Result<InFlightBody, CapacityRejection> {
        let reservation = self.reserve_body(bytes.len())?;
        Ok(InFlightBody {
            bytes,
            _reservation: reservation,
        })
    }

    #[cfg(any(test, feature = "sync-gate0-probe"))]
    pub(crate) fn transport_snapshot(&self) -> TransportCapacitySnapshot {
        TransportCapacitySnapshot::from_owner(&self.transport)
    }

    #[cfg(any(test, feature = "sync-gate0-probe"))]
    pub(crate) fn body_snapshot(&self) -> InFlightBodyCapacitySnapshot {
        InFlightBodyCapacitySnapshot::from_owner(&self.body)
    }
}

#[cfg(test)]
pub(crate) struct TransportChunk {
    bytes: Vec<u8>,
    _reservation: ReservationGuard,
}

#[cfg(test)]
impl TransportChunk {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
pub(crate) struct InFlightBody {
    bytes: Vec<u8>,
    _reservation: ReservationGuard,
}

#[cfg(test)]
impl InFlightBody {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_transport_and_body_objects_hold_live_guards() {
        let owner = SyntheticIngressOwner::default();
        let transport = owner.receive_transport(vec![1; 7]).unwrap();
        let body = owner.receive_body(vec![2; 11]).unwrap();
        assert_eq!(transport.bytes().len(), 7);
        assert_eq!(body.bytes().len(), 11);
        assert_eq!(owner.transport_snapshot().layer().current_bytes(), 7);
        assert_eq!(owner.body_snapshot().layer().current_bytes(), 11);
        drop((transport, body));
        assert_eq!(owner.transport_snapshot().layer().current_bytes(), 0);
        assert_eq!(owner.body_snapshot().layer().current_bytes(), 0);
    }
}
