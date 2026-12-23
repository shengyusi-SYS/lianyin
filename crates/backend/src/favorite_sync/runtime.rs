use super::catalog_update::CatalogOperations;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::Semaphore;

pub(crate) struct WebDavScanSlots {
    pub(crate) source: Arc<Semaphore>,
    pub(crate) directories: Semaphore,
    pub(crate) files: Semaphore,
    pub(crate) auxiliary: Arc<Semaphore>,
}

#[derive(Clone)]
pub(crate) struct FavoriteSyncRuntime {
    pub(super) semaphore: Arc<Semaphore>,
    pub(super) catalog: Arc<CatalogOperations>,
    webdav: Arc<Mutex<HashMap<String, Weak<WebDavScanSlots>>>>,
}

impl Default for FavoriteSyncRuntime {
    fn default() -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(4)),
            catalog: Arc::new(CatalogOperations::default()),
            webdav: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl FavoriteSyncRuntime {
    pub(crate) fn webdav_scan_slots(&self, source_id: &str) -> Arc<WebDavScanSlots> {
        let mut slots = self.webdav.lock().expect("WebDAV scan slots poisoned");
        if let Some(slots) = slots.get(source_id).and_then(Weak::upgrade) {
            return slots;
        }
        slots.retain(|_, active| active.strong_count() > 0);
        let source = Arc::new(WebDavScanSlots {
            source: Arc::new(Semaphore::new(3)),
            directories: Semaphore::new(2),
            files: Semaphore::new(2),
            auxiliary: Arc::new(Semaphore::new(1)),
        });
        slots.insert(source_id.to_owned(), Arc::downgrade(&source));
        source
    }
}
