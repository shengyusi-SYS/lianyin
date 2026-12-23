use super::*;

impl DeviceAccessCoordinator {
    #[cfg(not(feature = "local-preview"))]
    pub(crate) async fn audio_source_clock(
        &self,
        endpoint_id: EndpointId,
    ) -> Option<crate::music_player::AudioSourceClock> {
        let registry = self.endpoint_clock_registry()?;
        call!(registry, |reply| EndpointClockRegistryMessage::AcquireSourceClock {
            endpoint_id,
            reply
        })
        .ok()
        .flatten()
    }

    #[cfg(not(feature = "local-preview"))]
    pub(crate) async fn ensure_session_clock_binding_member(
        &self,
        session_id: &str,
        expected: &DeviceSession,
    ) -> Option<crate::music_player::RendererClockWait> {
        let registry = self.endpoint_clock_registry()?;
        // Serialize registration with removal of this exact session.
        // The readiness wait never holds this lock.
        let sessions = self.device_sessions.lock().await;
        if sessions.get(session_id).is_none_or(|current| {
            !Self::session_cleanup_identity_matches(current, expected)
                || !matches!(current.state, DeviceSessionState::Active)
        }) {
            return None;
        }
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            call!(registry, |reply| EndpointClockRegistryMessage::EnsureBindingMember {
                endpoint_id: expected.endpoint_id,
                device_id: expected.device_id.clone(),
                session_id: session_id.to_owned(),
                reply
            })
            .ok()
            .flatten()
        })
        .await
        .ok()
        .flatten()
    }

    pub async fn reset_endpoint_clock_if_stale(&self, endpoint_id: EndpointId) {
        let Some(registry) = self.endpoint_clock_registry() else {
            return;
        };
        if call!(registry, |reply| {
            EndpointClockRegistryMessage::ResetEndpointClockIfStale { endpoint_id, reply }
        })
        .is_err()
        {
            tracing::warn!(%endpoint_id, "failed to conditionally reset stale endpoint clock");
        }
    }

    #[cfg(test)]
    pub async fn ensure_renderer_clock_capability(
        &self,
        endpoint_id: EndpointId,
        device_id: &str,
        max_wait: std::time::Duration,
    ) -> Option<crate::music_player::EndpointClockSessionCapability> {
        let registry = self.endpoint_clock_registry()?;
        tokio::time::timeout(max_wait, async {
            call!(registry, |reply| EndpointClockRegistryMessage::WatchRendererClock {
                endpoint_id,
                device_id: device_id.to_owned(),
                reply
            })
            .ok()
            .flatten()?
            .wait()
            .await
        })
        .await
        .ok()
        .flatten()
    }
}
