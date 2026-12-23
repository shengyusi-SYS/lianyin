use std::sync::{Mutex, OnceLock};

use jni::objects::{Global, JClass};
use lianyin_share::structs::{
    emit::ControlAuthorityChangedMsg,
    invoke::Ivk,
    player_state::{ZoneControlAuthoritySnapshot, ZoneId},
};

use crate::invoke_sender::InvokeSender;
use crate::plugin::system_media::authority::{AcceptedAuthorityState, AuthorityApplyOutcome, AuthorityIngress};
use crate::plugin::system_media::projection::{
    ArtworkRequest, NotificationState, NotificationUpdate, publish_notification_update,
};

use super::publish_token::PublishToken;

pub(super) static INVOKE_SENDER: OnceLock<tokio::sync::mpsc::WeakSender<Ivk>> = OnceLock::new();
pub(super) static TOKIO_RT: OnceLock<tokio::runtime::Handle> = OnceLock::new();
pub(super) static MEDIA_HELPER_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();
pub(super) static DEVICE_CHANGE_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<()>> = OnceLock::new();

static MEDIA_CACHE: Mutex<Option<NotificationState>> = Mutex::new(None);
static AUTHORITY_INGRESS: OnceLock<Mutex<AuthorityIngress>> = OnceLock::new();

pub(super) fn active_invoke_sender() -> Option<InvokeSender> {
    Some(InvokeSender {
        ivk_tx: INVOKE_SENDER.get()?.upgrade()?,
    })
}

pub(super) fn with_cache<F, R>(f: F) -> R
where
    F: FnOnce(&mut NotificationState) -> R,
{
    let mut lock = MEDIA_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = lock.get_or_insert_with(NotificationState::default);
    f(cache)
}

pub(super) fn publish_cache_update(
    update: impl FnOnce(&mut NotificationState) -> NotificationUpdate,
) -> Option<ArtworkRequest> {
    publish_notification_update(&MEDIA_CACHE, update, super::java_bridge::apply_notification_snapshot)
}

pub(super) fn accepted_authority_state() -> AcceptedAuthorityState {
    AUTHORITY_INGRESS
        .get_or_init(|| Mutex::new(AuthorityIngress::default()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .accepted_state()
}

pub(super) fn active_zone_id() -> Option<ZoneId> {
    accepted_authority_state().active_zone_id
}

pub(super) fn active_zone_authority_revision() -> u64 {
    accepted_authority_state()
        .publication
        .map(|publication| publication.control_authority_revision)
        .unwrap_or(0)
}

pub(super) fn active_publish_token() -> PublishToken {
    accepted_authority_state().publish_token
}

pub(super) fn authority_routing_zone_id(snapshot: &ZoneControlAuthoritySnapshot) -> Option<ZoneId> {
    if snapshot.control_authority_revision == 0 {
        return None;
    }

    snapshot.authority.target().map(|target| target.zone_id.clone())
}

pub(super) fn sync_active_zone_authority(publication: &ControlAuthorityChangedMsg) -> AuthorityApplyOutcome {
    let ingress = AUTHORITY_INGRESS.get_or_init(|| Mutex::new(AuthorityIngress::default()));
    let mut ingress = ingress.lock().unwrap_or_else(|error| error.into_inner());
    ingress.apply(publication)
}

pub(super) fn current_active_zone_authority_publication() -> Option<ControlAuthorityChangedMsg> {
    accepted_authority_state().publication
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::{
        emit::ControlAuthorityChangedMsg,
        player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState},
    };

    use super::{
        AUTHORITY_INGRESS, active_publish_token, active_zone_authority_revision, active_zone_id,
        authority_routing_zone_id, sync_active_zone_authority, with_cache,
    };

    fn reset_android_active_zone_test_state() {
        if let Some(ingress) = AUTHORITY_INGRESS.get()
            && let Ok(mut guard) = ingress.lock()
        {
            *guard = Default::default();
        }
    }

    fn publication(
        publication_revision: u64,
        control_authority_revision: u64,
        authority: ZoneControlAuthorityState,
    ) -> ControlAuthorityChangedMsg {
        ControlAuthorityChangedMsg {
            publication_revision,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision,
                authority,
                summaries: Vec::new(),
            },
        }
    }

    #[test]
    fn android_active_zone_authority_ignores_revision_zero_routes() {
        reset_android_active_zone_test_state();

        sync_active_zone_authority(&publication(
            1,
            0,
            ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-a".to_string())),
            },
        ));

        assert!(active_zone_id().is_none());
        assert_eq!(active_zone_authority_revision(), 0);
    }

    #[test]
    fn android_active_zone_authority_tracks_authority_snapshot_route() {
        reset_android_active_zone_test_state();
        let applied = sync_active_zone_authority(&publication(
            1,
            1,
            ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
        ));
        assert_eq!(applied.current.active_zone_id.as_deref(), Some("zone-b"));
        assert_eq!(applied.current.publish_token.zone_id.as_deref(), Some("zone-b"));
        assert_eq!(
            applied
                .current
                .publication
                .as_ref()
                .map(|publication| publication.control_authority_revision),
            Some(applied.current.publish_token.authority_revision)
        );
        assert_eq!(active_zone_id().as_deref(), Some("zone-b"));
        assert_eq!(active_publish_token().publish_generation, 1);

        sync_active_zone_authority(&publication(
            2,
            2,
            ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-c".to_string())),
            },
        ));
        assert_eq!(active_zone_id().as_deref(), Some("zone-c"));
        assert_eq!(active_publish_token().publish_generation, 2);

        sync_active_zone_authority(&publication(
            3,
            3,
            ZoneControlAuthorityState::Frozen { last_target: None },
        ));
        assert!(active_zone_id().is_none());
        assert_eq!(active_zone_authority_revision(), 3);
        assert_eq!(active_publish_token().publish_generation, 3);
    }

    #[test]
    fn android_media_cache_syncs_to_active_publish_token() {
        reset_android_active_zone_test_state();

        sync_active_zone_authority(&publication(
            1,
            1,
            ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
        ));

        with_cache(|cache| cache.clear_for_authority_change(active_publish_token()));

        let cached_token = with_cache(|cache| cache.publish_token.clone());
        assert_eq!(cached_token, active_publish_token());
    }
    #[test]
    fn android_active_zone_authority_rejects_stale_revision_overwrite() {
        reset_android_active_zone_test_state();
        sync_active_zone_authority(&publication(
            5,
            5,
            ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-new".to_string()),
            },
        ));
        sync_active_zone_authority(&publication(
            4,
            4,
            ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-old".to_string()),
            },
        ));

        assert_eq!(active_zone_id().as_deref(), Some("zone-new"));
        assert_eq!(active_zone_authority_revision(), 5);
    }

    #[test]
    fn android_active_zone_authority_routing_zone_uses_active_or_last_zone() {
        assert_eq!(
            authority_routing_zone_id(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 0,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target("zone-bootstrap".to_string())
                },
                summaries: Vec::new(),
            }),
            None
        );

        assert_eq!(
            authority_routing_zone_id(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target("zone-a".to_string())
                },
                summaries: Vec::new(),
            })
            .as_deref(),
            Some("zone-a")
        );

        assert_eq!(
            authority_routing_zone_id(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 2,
                authority: ZoneControlAuthorityState::Frozen {
                    last_target: Some(crate::zone_test_support::target("zone-b".to_string()))
                },
                summaries: Vec::new(),
            })
            .as_deref(),
            Some("zone-b")
        );

        assert_eq!(
            authority_routing_zone_id(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 3,
                authority: ZoneControlAuthorityState::Frozen { last_target: None },
                summaries: Vec::new(),
            }),
            None
        );
    }
}

pub(super) fn sync_shared_observation(
    observation: &lianyin_share::structs::emit::ZoneSharedObservationMsg,
) -> Option<(
    AcceptedAuthorityState,
    Option<lianyin_share::structs::player_state::PlayerState>,
)> {
    AUTHORITY_INGRESS
        .get_or_init(|| Mutex::new(AuthorityIngress::default()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .apply_shared_observation(observation)
}

pub(super) fn sync_local_sync(
    snapshot: &lianyin_share::structs::player_state::ZoneSyncSnapshot,
) -> Option<AcceptedAuthorityState> {
    AUTHORITY_INGRESS
        .get_or_init(|| Mutex::new(AuthorityIngress::default()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .apply_local_sync(snapshot)
}

pub(super) fn sync_local_player(
    player: &lianyin_share::structs::player_state::PlayerState,
) -> Option<AcceptedAuthorityState> {
    AUTHORITY_INGRESS
        .get_or_init(|| Mutex::new(AuthorityIngress::default()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .apply_local_player(player)
}

pub(super) fn sync_local_metadata(
    musics: &[lianyin_share::structs::music::MusicMeta],
) -> Option<AcceptedAuthorityState> {
    AUTHORITY_INGRESS
        .get_or_init(|| Mutex::new(AuthorityIngress::default()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .apply_local_metadata(musics)
}
