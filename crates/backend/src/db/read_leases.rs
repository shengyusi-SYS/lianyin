//! In-flight reads registered while their owner's configuration transaction is locked.
use std::{
    collections::HashMap,
    hash::Hash,
    sync::{Arc, Mutex, Weak},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(super) struct ReadLeases<K>(Arc<Mutex<HashMap<K, Weak<CancellationToken>>>>);

impl<K> Default for ReadLeases<K> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<K: Clone + Eq + Hash> ReadLeases<K> {
    pub(super) fn begin(&self, key: K) -> ReadLease<K> {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let token = entries.get(&key).and_then(Weak::upgrade).unwrap_or_else(|| {
            let token = Arc::new(CancellationToken::new());
            entries.insert(key.clone(), Arc::downgrade(&token));
            token
        });
        ReadLease {
            key,
            token,
            registry: self.clone(),
        }
    }

    pub(super) fn has_active(&self, mut matches: impl FnMut(&K) -> bool) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(key, token)| matches(key) && token.strong_count() != 0)
    }

    pub(super) fn invalidate(&self, mut matches: impl FnMut(&K) -> bool) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).retain(|key, entry| {
            if matches(key) {
                if let Some(token) = entry.upgrade() {
                    token.cancel()
                }
                false
            } else {
                true
            }
        });
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }
}

pub(crate) struct ReadLease<K: Eq + Hash> {
    key: K,
    token: Arc<CancellationToken>,
    registry: ReadLeases<K>,
}

impl<K: Eq + Hash> ReadLease<K> {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }
    pub(crate) async fn cancelled(&self) {
        self.token.cancelled().await
    }
}

impl<K: Eq + Hash> Drop for ReadLease<K> {
    fn drop(&mut self) {
        let mut entries = self.registry.0.lock().unwrap_or_else(|e| e.into_inner());
        if Arc::strong_count(&self.token) == 1
            && entries
                .get(&self.key)
                .is_some_and(|current| current.ptr_eq(&Arc::downgrade(&self.token)))
        {
            entries.remove(&self.key);
        }
    }
}
