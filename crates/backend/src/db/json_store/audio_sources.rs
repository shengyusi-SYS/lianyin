//! Source configuration and the read grants attached to a committed publication.
use super::{JsonStore, NetworkPolicy, PeerProfile, Permissions};
use crate::db::read_leases::ReadLease;
use anyhow::{Result, anyhow};
use iroh::EndpointId;
use lianyin_share::structs::{
    audio_input::{AudioSource, PublishedAudioSource},
    identity::PeerRelationViewKind,
};
use uuid::Uuid;

pub(crate) type AudioSourceRead = ReadLease<(Uuid, EndpointId)>;

#[derive(thiserror::Error, Debug)]
pub(crate) enum AudioSourceAccessError {
    #[error("Audio source access is not granted.")]
    Denied,
    #[error("Audio source is not published.")]
    NotPublished,
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

fn can_read(peer: &PeerProfile, policy: &NetworkPolicy) -> bool {
    let facts = peer.relationship_facts(policy);
    facts.kinds.iter().any(|kind| {
        matches!(
            kind,
            PeerRelationViewKind::BoundDevice | PeerRelationViewKind::OutboundAuthorized
        )
    }) && facts
        .effective_outbound_permissions
        .contains(Permissions::AUDIO_SOURCE_READ)
}

impl JsonStore {
    pub(crate) fn audio_sources(&self) -> Result<Vec<AudioSource>> {
        Ok(self.load("audio_sources.json")?.unwrap_or_default())
    }

    // Write, revoke and enroll use the same lock as peer permission commits. A
    // later re-grant creates a new lease even when the old response is still closing.
    fn edit_audio_sources<T>(
        &self,
        id: Uuid,
        edit: impl FnOnce(&mut Vec<AudioSource>) -> Result<(T, bool)>,
    ) -> Result<T> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut sources = self.audio_sources()?;
        let (result, invalidate) = edit(&mut sources)?;
        self.save_inner("audio_sources.json", &sources)?;
        if invalidate {
            self.audio_source_reads.invalidate(|(source, _)| *source == id);
        }
        Ok(result)
    }

    pub(crate) fn save_audio_source(&self, mut source: AudioSource) -> Result<AudioSource> {
        self.edit_audio_sources(source.id, |sources| {
            let mut changed_location = false;
            if let Some(existing) = sources.iter_mut().find(|s| s.id == source.id) {
                changed_location = existing.location != source.location;
                source.published = existing.published;
                *existing = source.clone();
            } else {
                sources.push(source.clone());
            }
            Ok((source, changed_location))
        })
    }

    pub(crate) fn set_audio_source_published(&self, id: Uuid, published: bool) -> Result<()> {
        self.edit_audio_sources(id, |sources| {
            let source = sources
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or_else(|| anyhow!("Audio source not found."))?;
            source.published = published;
            Ok(((), !published))
        })
    }

    pub(crate) fn delete_audio_source(&self, id: Uuid) -> Result<()> {
        self.edit_audio_sources(id, |sources| {
            sources.retain(|s| s.id != id);
            Ok(((), true))
        })
    }

    fn require_audio_source_reader(&self, remote: EndpointId) -> Result<(), AudioSourceAccessError> {
        let policy: NetworkPolicy = self.load("network_policy.json")?.unwrap_or_default();
        let peers: Vec<PeerProfile> = self.load("peers.json")?.unwrap_or_default();
        if peers.iter().any(|p| p.public_key == remote && can_read(p, &policy)) {
            Ok(())
        } else {
            Err(AudioSourceAccessError::Denied)
        }
    }

    pub(crate) fn peer_audio_sources(
        &self,
        remote: EndpointId,
    ) -> Result<Vec<PublishedAudioSource>, AudioSourceAccessError> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        self.require_audio_source_reader(remote)?;
        Ok(self
            .audio_sources()?
            .iter()
            .filter(|source| source.location.is_enabled())
            .filter_map(AudioSource::publication)
            .collect())
    }

    pub(crate) fn begin_audio_source_read(
        &self,
        remote: EndpointId,
        id: Uuid,
    ) -> Result<(AudioSource, AudioSourceRead), AudioSourceAccessError> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        self.require_audio_source_reader(remote)?;
        let source = self
            .audio_sources()?
            .into_iter()
            .find(|s| s.id == id && s.published && s.location.kind().is_available())
            .ok_or(AudioSourceAccessError::NotPublished)?;
        Ok((source, self.audio_source_reads.begin((id, remote))))
    }

    pub(crate) fn has_audio_source_read(&self, remote: EndpointId) -> bool {
        self.audio_source_reads.has_active(|(_, reader)| *reader == remote)
    }

    pub(super) fn refresh_audio_source_reader(&self, peer: &PeerProfile, policy: &NetworkPolicy) {
        if !can_read(peer, policy) {
            self.audio_source_reads
                .invalidate(|(_, remote)| *remote == peer.public_key);
        }
    }
}
