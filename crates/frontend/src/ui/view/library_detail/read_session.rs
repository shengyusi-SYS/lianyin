use bevy::{ecs::world::CommandQueue, prelude::*};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    emit::{RemoteLibraryReadProgressMsg, RemoteLibraryReadStage},
    invoke::{InvalidateRemoteLibraryReadInvoke, InvokeSenderTrait, RemoteLibraryReadScope, SourceSortDescriptor},
    music_list::{SortField, SortOrder},
};

use crate::{invoke_sender::InvokeSender, plugin::AsyncTask};

#[derive(Component, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LibraryDetailActiveRemoteReadScope(pub Option<RemoteLibraryReadScope>);

#[derive(Component, Clone, Debug)]
pub(crate) struct RemoteLibraryReadProgressState {
    scope: Option<RemoteLibraryReadScope>,
    stage: RemoteLibraryReadStage,
    loaded_count: u64,
    total_count: Option<u64>,
    display_loaded_count: u64,
    display_total_count: Option<u64>,
    page_index: u32,
    has_more: bool,
    message: Option<String>,
    terminal: bool,
}

impl Default for RemoteLibraryReadProgressState {
    fn default() -> Self {
        Self {
            scope: None,
            stage: RemoteLibraryReadStage::Started,
            loaded_count: 0,
            total_count: None,
            display_loaded_count: 0,
            display_total_count: None,
            page_index: 0,
            has_more: false,
            message: None,
            terminal: false,
        }
    }
}

impl RemoteLibraryReadProgressState {
    pub(crate) fn started(scope: RemoteLibraryReadScope) -> Self {
        Self {
            scope: Some(scope),
            stage: RemoteLibraryReadStage::Started,
            ..Default::default()
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn timed_out(scope: RemoteLibraryReadScope) -> Self {
        Self {
            scope: Some(scope),
            stage: RemoteLibraryReadStage::TimedOut,
            terminal: true,
            ..Default::default()
        }
    }

    pub(crate) fn apply_progress(&mut self, progress: RemoteLibraryReadProgressMsg) {
        let Some(active_scope) = self.scope.as_ref() else {
            return;
        };
        if !scope_matches_active_scope(active_scope, &progress.scope) || self.terminal {
            return;
        }

        if progress.stage == RemoteLibraryReadStage::ContextInvalidated {
            self.terminal = true;
            return;
        }

        self.stage = progress.stage;
        self.loaded_count = progress.loaded_count;
        self.total_count = progress.total_count;
        self.display_loaded_count = progress.display_loaded_count;
        self.display_total_count = progress.display_total_count;
        self.page_index = progress.page_index;
        self.has_more = progress.has_more;
        self.message = progress.message;
        self.terminal = matches!(
            progress.stage,
            RemoteLibraryReadStage::Finished | RemoteLibraryReadStage::TimedOut | RemoteLibraryReadStage::Failed
        );
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn stage(&self) -> RemoteLibraryReadStage {
        self.stage
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_terminal(&self) -> bool {
        self.terminal
    }
}

pub(crate) fn build_remote_read_scope(
    page_instance_id: String,
    request_generation: u64,
    endpoint_id: String,
    library_id: String,
    sort_field: SortField,
    sort_order: SortOrder,
) -> RemoteLibraryReadScope {
    RemoteLibraryReadScope {
        page_instance_id,
        request_generation,
        endpoint_id,
        library_id,
        sort: SourceSortDescriptor {
            field: sort_field,
            order: sort_order,
        },
    }
}

pub(crate) fn scope_matches_active_scope(active: &RemoteLibraryReadScope, candidate: &RemoteLibraryReadScope) -> bool {
    active == candidate
}

pub(crate) fn progress_matches_active_scope(
    active: &RemoteLibraryReadScope,
    progress: &RemoteLibraryReadProgressMsg,
) -> bool {
    scope_matches_active_scope(active, &progress.scope)
}

pub(crate) fn active_scope_matches_container(
    world: &World,
    container_id: Entity,
    scope: Option<&RemoteLibraryReadScope>,
) -> bool {
    let Some(scope) = scope else {
        return true;
    };

    world
        .get::<LibraryDetailActiveRemoteReadScope>(container_id)
        .and_then(|active| active.0.as_ref())
        .is_some_and(|active| scope_matches_active_scope(active, scope))
}

pub(crate) fn trigger_remote_read_invalidation(commands: &mut Commands, scope: RemoteLibraryReadScope) {
    commands.trigger(AsyncTask::spawn(async move |ivk: InvokeSender| {
        let _ = ivk
            .invalidate_remote_library_read(InvalidateRemoteLibraryReadInvoke { scope })
            .await;
        Ok(CommandQueue::default())
    }));
}

pub(crate) fn remote_read_progress_text(i18n: &crate::i18n::I18n, state: &RemoteLibraryReadProgressState) -> String {
    let mut count_args = FluentArgs::new();
    count_args.set("loaded", state.display_loaded_count.to_string());
    count_args.set(
        "total",
        state
            .display_total_count
            .map(|value| value.to_string())
            .unwrap_or_else(|| "?".to_string()),
    );

    match state.stage {
        RemoteLibraryReadStage::Started => i18n.t("library-detail-remote-read-started"),
        RemoteLibraryReadStage::FirstPageReceived | RemoteLibraryReadStage::LoadingMore => {
            i18n.t_args("library-detail-remote-read-progress", &count_args)
        }
        RemoteLibraryReadStage::Finished => i18n.t_args("library-detail-remote-read-progress", &count_args),
        RemoteLibraryReadStage::TimedOut => i18n.t_args("library-detail-remote-read-timeout", &count_args),
        RemoteLibraryReadStage::Failed => {
            let mut args = count_args;
            args.set(
                "reason",
                state
                    .message
                    .clone()
                    .unwrap_or_else(|| i18n.t("library-detail-load-failed")),
            );
            i18n.t_args("library-detail-remote-read-failed", &args)
        }
        RemoteLibraryReadStage::ContextInvalidated => i18n.t("loading"),
    }
}

#[cfg(test)]
mod tests {
    use crate::i18n::build_i18n;

    use super::*;

    fn test_scope(
        page_instance_id: &str,
        request_generation: u64,
        field: SortField,
        order: SortOrder,
    ) -> RemoteLibraryReadScope {
        build_remote_read_scope(
            page_instance_id.to_string(),
            request_generation,
            "peer-1".to_string(),
            "lib-1".to_string(),
            field,
            order,
        )
    }

    fn test_active_scope(
        page_instance_id: &str,
        request_generation: u64,
        field: SortField,
        order: SortOrder,
    ) -> RemoteLibraryReadScope {
        test_scope(page_instance_id, request_generation, field, order)
    }

    fn test_progress(
        page_instance_id: &str,
        request_generation: u64,
        field: SortField,
        order: SortOrder,
    ) -> RemoteLibraryReadProgressMsg {
        RemoteLibraryReadProgressMsg {
            scope: test_scope(page_instance_id, request_generation, field, order),
            stage: RemoteLibraryReadStage::LoadingMore,
            loaded_count: 20,
            total_count: Some(100),
            display_loaded_count: 18,
            display_total_count: Some(98),
            page_index: 2,
            has_more: true,
            elapsed_ms: 123,
            message: None,
        }
    }

    #[test]
    fn library_detail_remote_read_progress_ignores_mismatched_generation() {
        let active = test_active_scope("page-1", 4, SortField::Title, SortOrder::Asc);
        let stale = test_progress("page-1", 3, SortField::Title, SortOrder::Asc);

        assert!(!progress_matches_active_scope(&active, &stale));
    }

    #[test]
    fn library_detail_remote_read_apply_guard_rejects_mismatched_sort() {
        let active = test_active_scope("page-1", 5, SortField::Artist, SortOrder::Desc);
        let stale = test_scope("page-1", 5, SortField::Title, SortOrder::Desc);

        assert!(!scope_matches_active_scope(&active, &stale));
    }

    #[test]
    fn library_detail_remote_read_terminal_progress_does_not_reenter_loading_state() {
        let mut state =
            RemoteLibraryReadProgressState::timed_out(test_active_scope("page-1", 6, SortField::Title, SortOrder::Asc));

        state.apply_progress(test_progress("page-1", 6, SortField::Title, SortOrder::Asc));

        assert!(state.is_terminal());
        assert_eq!(state.stage(), RemoteLibraryReadStage::TimedOut);
    }

    #[test]
    fn library_detail_remote_read_progress_text_prefers_display_counts() {
        let mut state =
            RemoteLibraryReadProgressState::started(test_active_scope("page-1", 7, SortField::Title, SortOrder::Asc));
        let i18n = build_i18n("en");

        state.apply_progress(test_progress("page-1", 7, SortField::Title, SortOrder::Asc));

        let text = remote_read_progress_text(&i18n, &state);

        assert_eq!(text, "Loading remote library: 18 / 98 tracks");
    }
}
