//! Join two independent events without holding the storage lock in an actor.
//! The last network receipt is the cutoff. A release report may arrive while
//! the write is queued. A later receipt must drop already settled executions.
use std::sync::{Arc, Weak};

use parking_lot::Mutex;

use super::{AppDb, CacheWriter, RetentionPolicy, Verification, VerificationResult};

#[derive(Default)]
pub(crate) struct PlaybackEligibility(Mutex<Eligibility>);

#[derive(Default)]
struct Eligibility {
    /// An execution owns only its lifetime. Never keep it active by passing
    /// a strong reference to a background writer.
    grants: Vec<(Weak<()>, RetentionPolicy)>,
    sealed: Option<CacheWriter>,
    submitted: Option<(AppDb, VerificationResult, RetentionPolicy)>,
}

impl PlaybackEligibility {
    pub(crate) fn outcome(&self) -> &'static str {
        let state = self.0.lock();
        if state.submitted.is_some() {
            "submitted"
        } else if state.sealed.is_some() {
            "not_presented"
        } else {
            "retained_read"
        }
    }

    pub(crate) fn mismatched(&self) -> bool {
        self.0
            .lock()
            .submitted
            .as_ref()
            .is_some_and(|(_, result, _)| matches!(result.get(), Some(Verification::Mismatch)))
    }

    pub(crate) fn presented(&self, lease: &Arc<()>, grant: &RetentionPolicy) {
        let mut state = self.0.lock();
        if let Some((db, key, saved)) = state.submitted.as_mut() {
            // A second zone can become eligible after the first handed off a
            // private copy. Queue behind publication, never download again.
            if grant.target.is_some()
                && (saved.target.is_none() || (saved.skip_lossy_upscales && !grant.skip_lossy_upscales))
            {
                db.complete_copy_sender()
                    .promote(db.clone(), key.clone(), None, grant.clone());
                *saved = grant.clone();
            }
        } else if let Some(writer) = state.sealed.take() {
            state.submit(writer, grant);
        } else {
            state.grants.push((Arc::downgrade(lease), grant.clone()));
        }
    }

    /// Called on receipt, before dispatching the write. Gaps may finish writing
    /// out of order, but only the last receipt can complete the whole file.
    pub(crate) fn receiving(&self) {
        self.0.lock().grants.retain(|(lease, _)| lease.strong_count() != 0);
    }

    pub(crate) fn seal(&self, slot: &mut Option<CacheWriter>) {
        if slot.as_ref().is_none_or(|writer| !writer.is_complete()) {
            return;
        }
        let Some(mut writer) = slot.take() else { return };
        let mut state = self.0.lock();
        if state.grants.is_empty() {
            // A complete preload may never be heard. Flush on the blocking
            // writer and recheck any report received while flushing.
            drop(state);
            writer.checkpoint();
            state = self.0.lock();
        }
        let grant = std::mem::take(&mut state.grants)
            .into_iter()
            .map(|(_, policy)| policy)
            .max_by_key(|policy| (policy.target.is_some(), !policy.skip_lossy_upscales));
        match grant {
            Some(policy) => state.submit(writer, &policy),
            None => state.sealed = Some(writer),
        }
    }
}

impl Eligibility {
    fn submit(&mut self, mut writer: CacheWriter, policy: &RetentionPolicy) {
        writer.policy = Some(policy.clone());
        self.submitted = Some((writer.db.clone(), writer.verification.clone(), policy.clone()));
        CacheWriter::handoff_complete(&mut Some(writer));
    }
}
