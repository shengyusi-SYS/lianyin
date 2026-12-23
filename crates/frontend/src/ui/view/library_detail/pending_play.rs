use std::collections::HashMap;

use bevy::{input_focus::InputFocus, picking::Pickable, prelude::*, ui_widgets::RequestClose};
use ui_widget::{ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, design_system as ds, tokens};

use crate::{
    plugin::{DeferredTask, svg_icon::ResSvgIcons},
    ui::{
        popup::PopupLayer,
        ui_event::{
            RemoteLibraryAllSubtreeAttempt, RemoteLibraryAllSubtreeAttemptFinished,
            RemoteLibraryAllSubtreeAttemptOutcome, RemoteLibraryAllSubtreeAttemptStarted, WarningEvent,
        },
    },
};

use super::LibraryDetailPageInstanceId;

#[derive(Resource, Default, Clone, Debug)]
pub struct RemoteLibraryAllSubtreePending {
    pub active: Option<RemoteLibraryAllSubtreeAttempt>,
    last_page_instance_id: Option<String>,
    next_attempt_seq: u64,
    overlay: Option<Entity>,
}

impl RemoteLibraryAllSubtreePending {
    pub fn allocate_attempt(
        &mut self,
        page_instance_id: String,
        endpoint_id: String,
        library_id: String,
        sort: lianyin_share::structs::invoke::SourceSortDescriptor,
    ) -> Option<RemoteLibraryAllSubtreeAttempt> {
        if self.active.is_some() {
            return None;
        }
        if self.last_page_instance_id.as_deref() != Some(page_instance_id.as_str()) {
            self.next_attempt_seq = 0;
            self.last_page_instance_id = Some(page_instance_id.clone());
        }
        self.next_attempt_seq += 1;
        let attempt = RemoteLibraryAllSubtreeAttempt {
            page_instance_id,
            pending_attempt_seq: self.next_attempt_seq,
            endpoint_id,
            library_id,
            sort,
            play_scope: lianyin_share::structs::invoke::LibraryPlayScope::AllSubtree,
        };
        self.active = Some(attempt.clone());
        Some(attempt)
    }

    pub fn is_active_for_page(&self, page_instance_id: &str) -> bool {
        self.active
            .as_ref()
            .is_some_and(|attempt| attempt.page_instance_id == page_instance_id)
    }
}

#[derive(Component)]
pub(crate) struct RemoteLibraryAllSubtreePopupOverlay;

pub(crate) fn on_remote_library_allsubtree_attempt_started(
    ev: On<RemoteLibraryAllSubtreeAttemptStarted>,
    mut commands: Commands,
    popup_layers: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    focus: Res<InputFocus>,
    pages: Query<&LibraryDetailPageInstanceId>,
    mut pending: ResMut<RemoteLibraryAllSubtreePending>,
) {
    if !pending.active.as_ref().is_some_and(|active| {
        active.page_instance_id == ev.attempt.page_instance_id
            && active.pending_attempt_seq == ev.attempt.pending_attempt_seq
    }) || pending.overlay.is_some()
        || !pages.iter().any(|page| page.0 == ev.attempt.page_instance_id)
    {
        return;
    }
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found for remote allsubtree popup");
        return;
    };

    let overlay = commands
        .spawn((
            Name::new("remote_library_allsubtree_popup"),
            RemoteLibraryAllSubtreePopupOverlay,
            ChildOf(popup_layer),
            ds::ForeignOverlay {
                return_focus: focus.get(),
                backdrop: None,
            },
            ds::ModalFocusScope,
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                display: Display::Flex,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
            ThemeBackgroundColor(tokens::DIALOG_OVERLAY),
            GlobalZIndex(100),
        ))
        // Waiting is blocking. Back and native Escape consume the request without
        // cancelling playback; only the matching receipt/page invalidation retires it.
        .observe(|mut event: On<RequestClose>| event.propagate(false))
        .id();
    let label = i18n.t("library-detail-allsubtree-loading");
    let dialog = commands
        .spawn((
            ChildOf(overlay),
            Name::new("remote_library_allsubtree_popup_card"),
            ds::modal_surface(label.clone()),
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                min_width: Val::Px(280.0),
                max_width: Val::Px(360.0),
                row_gap: Val::Px(16.0),
                padding: UiRect::axes(Val::Px(24.0), Val::Px(24.0)),
                border: UiRect::all(Val::Px(1.0)),
                border_radius: BorderRadius::all(Val::Px(12.0)),
                ..default()
            },
            ThemeBackgroundColor(tokens::DIALOG_BG),
            ThemeBorderColor(tokens::DIALOG_BORDER),
            children![
                (
                    icons.icons.refresh_cw(),
                    Node {
                        width: Val::Px(40.0),
                        height: Val::Px(40.0),
                        ..default()
                    }
                ),
                (
                    Text::new(label),
                    (
                        TextFont {
                            font_size: bevy::text::FontSize::Px(14.0),
                            ..default()
                        },
                        TextLayout {
                            justify: Justify::Center,
                            ..default()
                        },
                    ),
                    ThemeTextColor(tokens::TEXT_PRIMARY),
                ),
            ],
        ))
        .id();
    commands.entity(overlay).insert(ds::ModalParts { dialog });
    pending.overlay = Some(overlay);
    info!(
        page_instance_id = %ev.attempt.page_instance_id,
        pending_attempt_seq = ev.attempt.pending_attempt_seq,
        endpoint_id = %ev.attempt.endpoint_id,
        library_id = %ev.attempt.library_id,
        "remote allsubtree popup opened"
    );
}

pub(crate) fn on_remote_library_allsubtree_attempt_finished(
    ev: On<RemoteLibraryAllSubtreeAttemptFinished>,
    mut commands: Commands,
    mut pending: ResMut<RemoteLibraryAllSubtreePending>,
) {
    let Some(active) = pending.active.clone() else {
        info!(
            finished_page_instance_id = %ev.page_instance_id,
            finished_pending_attempt_seq = ev.pending_attempt_seq,
            "remote allsubtree result arrived after pending cleared; treated as stale"
        );
        return;
    };

    if active.page_instance_id != ev.page_instance_id || active.pending_attempt_seq != ev.pending_attempt_seq {
        info!(
            active_page_instance_id = %active.page_instance_id,
            active_pending_attempt_seq = active.pending_attempt_seq,
            finished_page_instance_id = %ev.page_instance_id,
            finished_pending_attempt_seq = ev.pending_attempt_seq,
            "remote allsubtree stale result ignored"
        );
        return;
    }

    match &ev.outcome {
        RemoteLibraryAllSubtreeAttemptOutcome::Success => {
            info!(page_instance_id = %ev.page_instance_id, pending_attempt_seq = ev.pending_attempt_seq, "remote allsubtree popup closed on success");
        }
        RemoteLibraryAllSubtreeAttemptOutcome::Failure => {
            info!(
                page_instance_id = %ev.page_instance_id,
                pending_attempt_seq = ev.pending_attempt_seq,
                "remote allsubtree popup closed on failure"
            );
            commands.trigger(WarningEvent {
                i18n_key: "library-detail-allsubtree-failed".to_string(),
                args: HashMap::new(),
            });
        }
        RemoteLibraryAllSubtreeAttemptOutcome::ContextInvalidated => {
            info!(page_instance_id = %ev.page_instance_id, pending_attempt_seq = ev.pending_attempt_seq, "remote allsubtree popup closed on context invalidated");
        }
    }

    pending.active = None;
    if let Some(overlay) = pending.overlay.take() {
        // A result may arrive beneath a newer overlay. Retire this exact owner
        // regardless of stack position, without disturbing that layer's focus.
        commands
            .entity(overlay)
            .try_insert((Visibility::Hidden, Pickable::IGNORE))
            .remove::<ds::ForeignOverlay>();
        commands.trigger(DeferredTask::next(move |commands| {
            commands.entity(overlay).try_despawn();
        }));
    }
}
