//! 单次处理可见项时合并补图请求。仅在临时失败后为仍可见的绑定预约唤醒。
//! 队列和远端单曲保留自己的成员与曲目标识，不能降为本地补图。
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use bevy::{ecs::system::SystemParam, prelude::*, ui::CalculatedClip};
use lianyin_share::structs::{
    emit::CoverDemand,
    invoke::{EnsureCoversInvoke, FetchRemoteCoversInvoke, InvokeSenderTrait},
    music::MusicId,
    query::CatalogObjectRef,
};

use crate::ResourceClientCtx;
use ui_widget::UiUpdateDemand;

/// Owned by the binding, so a late response cannot transfer the retry budget
/// to another song. Waiting for a response never sets a wake-up deadline.
#[derive(Default, Component)]
pub(super) struct CoverRetry {
    attempts: u8,
    next: Option<Instant>,
}

impl CoverRetry {
    pub(super) fn schedule(&mut self) {
        let delays = [Duration::from_secs(1), Duration::from_secs(4)];
        if self.next.is_none()
            && let Some(delay) = delays.get(self.attempts as usize)
        {
            self.next = Some(Instant::now() + *delay);
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.next.is_some()
    }

    pub(super) fn resume(&mut self) {
        self.next = None;
        self.attempts += 1;
    }

    #[cfg(test)]
    pub(super) fn elapse(&mut self) {
        *self.next.as_mut().expect("retry scheduled") = Instant::now();
    }
}

#[derive(SystemParam)]
pub(super) struct CoverWindow<'w, 's> {
    clips: Query<'w, 's, (&'static CalculatedClip, &'static UiGlobalTransform)>,
    demand: Option<ResMut<'w, UiUpdateDemand>>,
}

impl CoverWindow<'_, '_> {
    pub(super) fn visible(&self, entity: Entity, visibility: &InheritedVisibility) -> bool {
        visibility.get()
            && self
                .clips
                .get(entity)
                .ok()
                .is_none_or(|(clip, transform)| clip.contains_point(transform.translation))
    }

    pub(super) fn due(&mut self, retry: &CoverRetry, entity: Entity, visibility: &InheritedVisibility) -> bool {
        let Some(deadline) = retry.next else { return false };
        #[cfg(any(target_os = "android", target_os = "ios"))]
        if crate::application_visibility::current_visibility()
            == crate::application_visibility::ActivityVisibility::Hidden
        {
            return false;
        }
        if !self.visible(entity, visibility) {
            return false;
        }
        if Instant::now() >= deadline {
            return true;
        }
        if let Some(demand) = self.demand.as_deref_mut() {
            demand.wake_at(deadline);
        }
        false
    }

    pub(super) fn demand(&mut self) -> Option<&mut UiUpdateDemand> {
        self.demand.as_deref_mut()
    }
}

pub(super) fn retry_hash(failed: &[CoverDemand], hash: &str, endpoint: Option<&str>) -> bool {
    failed.iter().any(|request| {
        matches!(request, CoverDemand::Hash { hash: key, endpoint_id }
        if key == hash && endpoint_id.as_deref() == endpoint)
    })
}

#[derive(Default)]
pub(super) struct MissingCovers {
    local: EnsureCoversInvoke,
    remote: HashMap<String, Vec<String>>,
}

impl MissingCovers {
    pub(super) fn hash(&mut self, hash: String, endpoint: Option<&str>) {
        let hashes = match endpoint {
            Some(id) => self.remote.entry(id.to_owned()).or_default(),
            None => &mut self.local.cover_hashes,
        };
        if !hashes.contains(&hash) {
            hashes.push(hash);
        }
    }

    pub(super) fn track(&mut self, id: &MusicId) {
        if !self.local.music_ids.contains(id) {
            self.local.music_ids.push(id.clone());
        }
    }

    pub(super) fn catalog(&mut self, object: &CatalogObjectRef) {
        if !self.local.catalog_objects.contains(object) {
            self.local.catalog_objects.push(object.clone());
        }
    }

    pub(super) fn dispatch(self, ctx: &ResourceClientCtx) {
        for (endpoint_id, cover_hashes) in self.remote {
            let sender = ctx.invoke_sender.clone();
            ctx.rt.spawn(async move {
                let _ = sender
                    .fetch_remote_covers(FetchRemoteCoversInvoke {
                        endpoint_id,
                        cover_hashes,
                    })
                    .await;
            });
        }
        let local = self.local;
        if !local.music_ids.is_empty() || !local.cover_hashes.is_empty() || !local.catalog_objects.is_empty() {
            let sender = ctx.invoke_sender.clone();
            ctx.rt.spawn(async move {
                let _ = sender.ensure_covers(local).await;
            });
        }
    }
}
