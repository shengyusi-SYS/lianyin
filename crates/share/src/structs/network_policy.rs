use serde::{Deserialize, Serialize};

use super::permission::Permissions;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkPolicy {
    /// Unknown 节点的默认权限
    pub unknown_default_permissions: Permissions,
    /// 是否允许被 Unknown 发现
    pub discoverable_to_unknown: bool,
    /// 是否自动记录发现的 Unknown 节点
    pub auto_track_unknown: bool,
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self {
            unknown_default_permissions: Permissions::empty(),
            discoverable_to_unknown: true,
            auto_track_unknown: true,
        }
    }
}

impl NetworkPolicy {
    pub fn normalized_unknown_default_permissions(&self) -> Permissions {
        self.unknown_default_permissions.normalize()
    }

    /// 私密模式（默认）
    pub fn private() -> Self {
        Self::default()
    }

    /// 公开曲库模式
    pub fn public_library() -> Self {
        Self {
            unknown_default_permissions: (Permissions::LIB_READ_META
                | Permissions::LIB_READ_DETAIL
                | Permissions::LIB_STREAM_AUDIO)
                .normalize(),
            ..Self::default()
        }
    }

    /// 公开+点歌模式
    pub fn public_jukebox() -> Self {
        Self {
            unknown_default_permissions: (Permissions::LIB_READ_META
                | Permissions::LIB_READ_DETAIL
                | Permissions::LIB_STREAM_AUDIO
                | Permissions::ZONE_QUEUE_EDIT)
                .normalize(),
            ..Self::default()
        }
    }

    /// 隐身模式
    pub fn stealth() -> Self {
        Self {
            discoverable_to_unknown: false,
            auto_track_unknown: false,
            ..Self::default()
        }
    }

    /// 仅邀请模式
    pub fn invite_only() -> Self {
        Self {
            discoverable_to_unknown: false,
            auto_track_unknown: true,
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_jukebox_includes_detail_for_shared_playback_lyrics() {
        let perms = NetworkPolicy::public_jukebox().normalized_unknown_default_permissions();

        assert!(perms.contains(Permissions::LIB_READ_META));
        assert!(perms.contains(Permissions::LIB_READ_DETAIL));
        assert!(perms.contains(Permissions::LIB_STREAM_AUDIO));
        assert!(perms.contains(Permissions::ZONE_QUEUE_EDIT));
    }
}
