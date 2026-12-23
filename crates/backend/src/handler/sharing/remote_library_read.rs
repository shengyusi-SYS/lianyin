use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use lianyin_share::structs::{
    emit::{RemoteLibraryReadProgressMsg, RemoteLibraryReadStage},
    invoke::{RemoteLibraryReadScope, SourceSortDescriptor, remote_library_sort_is_supported},
};

pub const FIRST_PAGE_SIZE: u32 = 200;
pub const CONTINUE_PAGE_SIZE: u32 = 1000;
/// 单页连续无结果的等待预算；每成功取得一页后重新计时。
pub const PAGE_REQUEST_BUDGET: Duration = Duration::from_secs(15);

#[derive(Clone, Default)]
pub struct RemoteLibraryReadRuntime {
    active_by_page: Arc<Mutex<HashMap<String, RemoteLibraryReadScope>>>,
}

impl RemoteLibraryReadRuntime {
    pub fn activate(&self, scope: &RemoteLibraryReadScope) {
        let mut active = self
            .active_by_page
            .lock()
            .expect("remote library read runtime poisoned");
        active.insert(scope.page_instance_id.clone(), scope.clone());
    }

    pub fn invalidate(&self, scope: &RemoteLibraryReadScope) {
        let mut active = self
            .active_by_page
            .lock()
            .expect("remote library read runtime poisoned");
        if active.get(&scope.page_instance_id) == Some(scope) {
            active.remove(&scope.page_instance_id);
        }
    }

    pub fn finish(&self, scope: &RemoteLibraryReadScope) {
        self.invalidate(scope);
    }

    pub fn is_active(&self, scope: &RemoteLibraryReadScope) -> bool {
        self.active_by_page
            .lock()
            .expect("remote library read runtime poisoned")
            .get(&scope.page_instance_id)
            == Some(scope)
    }

    pub fn ensure_active(&self, scope: &RemoteLibraryReadScope) -> Result<()> {
        if self.is_active(scope) {
            Ok(())
        } else {
            bail!("remote library read context invalidated")
        }
    }
}

pub fn build_progress(
    scope: &RemoteLibraryReadScope,
    stage: RemoteLibraryReadStage,
    loaded_count: u64,
    total_count: Option<u64>,
    display_loaded_count: u64,
    display_total_count: Option<u64>,
    page_index: u32,
    has_more: bool,
    started_at: Instant,
    message: Option<String>,
) -> RemoteLibraryReadProgressMsg {
    RemoteLibraryReadProgressMsg {
        scope: scope.clone(),
        stage,
        loaded_count,
        total_count,
        display_loaded_count,
        display_total_count,
        page_index,
        has_more,
        elapsed_ms: started_at.elapsed().as_millis() as u64,
        message,
    }
}

pub fn ensure_supported_remote_library_sort(sort: &SourceSortDescriptor) -> Result<()> {
    if remote_library_sort_is_supported(sort.field) {
        Ok(())
    } else {
        bail!("remote library sort is not supported: {:?}", sort.field)
    }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::{
        invoke::SourceSortDescriptor,
        music_list::{SortField, SortOrder},
    };

    use super::*;

    fn fake_scope(page_instance_id: &str, request_generation: u64, field: SortField) -> RemoteLibraryReadScope {
        RemoteLibraryReadScope {
            page_instance_id: page_instance_id.to_string(),
            request_generation,
            endpoint_id: "peer-1".to_string(),
            library_id: "lib-1".to_string(),
            sort: SourceSortDescriptor {
                field,
                order: SortOrder::Asc,
            },
        }
    }

    #[test]
    fn remote_library_runtime_new_generation_supersedes_same_page_old_scope() {
        let runtime = RemoteLibraryReadRuntime::default();
        let old_scope = fake_scope("page-1", 1, SortField::Title);
        let new_scope = fake_scope("page-1", 2, SortField::Artist);

        runtime.activate(&old_scope);
        runtime.activate(&new_scope);

        assert!(!runtime.is_active(&old_scope));
        assert!(runtime.is_active(&new_scope));
    }

    #[test]
    fn remote_library_runtime_invalidate_exact_scope_only() {
        let runtime = RemoteLibraryReadRuntime::default();
        let scope = fake_scope("page-1", 3, SortField::Album);
        runtime.activate(&scope);
        runtime.invalidate(&scope);

        assert!(!runtime.is_active(&scope));
    }

    #[test]
    fn remote_library_runtime_sort_guard_accepts_whitelist_sort() {
        let sort = SourceSortDescriptor {
            field: SortField::Duration,
            order: SortOrder::Desc,
        };

        assert!(ensure_supported_remote_library_sort(&sort).is_ok());
    }

    #[test]
    fn remote_library_runtime_sort_guard_rejects_non_whitelist_sort() {
        let sort = SourceSortDescriptor {
            field: SortField::DateAdded,
            order: SortOrder::Asc,
        };

        let err = ensure_supported_remote_library_sort(&sort).expect_err("date added must be rejected");

        assert!(err.to_string().contains("remote library sort is not supported"));
    }

    #[test]
    fn library_file_modified_sort_runtime_guard_rejects_before_remote_read() {
        let sort = SourceSortDescriptor {
            field: SortField::FileModified,
            order: SortOrder::Desc,
        };

        let err = ensure_supported_remote_library_sort(&sort)
            .expect_err("private file mtime must not enter remote library reads");

        assert!(err.to_string().contains("remote library sort is not supported"));
    }
}
