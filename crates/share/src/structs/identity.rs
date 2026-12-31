use anyhow::{Result, anyhow};
use iroh::{PublicKey, SecretKey};
use serde::{Deserialize, Serialize};

use crate::structs::network_policy::NetworkPolicy;
use crate::structs::permission::{DeviceRole, Permissions, UserRelation};

/// 本端对对方的授权态度（出站方向）
#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Default, Hash)]
pub enum OutboundTrust {
    /// 双向对等绑定（本端侧）
    Bound,
    /// 本端已授权对方
    Authorized,
    /// 未授权也未屏蔽（初始态）
    #[default]
    Unknown,
    /// 本端屏蔽对方
    Blocked,
}

/// 对方对本端的授权状态（入站方向，通过握手/通知获取）
#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Default, Hash)]
pub enum InboundTrust {
    /// 对方将本端设为绑定
    Bound,
    /// 对方已授权本端
    Authorized,
    /// 未知（对方未授权或握手未完成）
    #[default]
    Unknown,
}

/// 将对方发来的 OutboundTrust（对方对我们的态度）转换为本端 InboundTrust
impl From<OutboundTrust> for InboundTrust {
    fn from(outbound: OutboundTrust) -> Self {
        match outbound {
            OutboundTrust::Bound => InboundTrust::Bound,
            OutboundTrust::Authorized => InboundTrust::Authorized,
            OutboundTrust::Unknown | OutboundTrust::Blocked => InboundTrust::Unknown,
        }
    }
}

/// 对方的 offering 级别（通过 handshake 交换获知）
#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum OfferingLevel {
    /// 对陌生设备开放默认权限，可直接访问
    Public,
    /// 需要申请授权才能使用
    AuthRequired,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum DeviceType {
    Desktop = 0,
    Mobile = 1,
    HeadlessService = 2, // 纯后台服务，适合做家庭主控节点
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Default)]
pub enum DisplayNameSource {
    Bootstrap,
    #[default]
    UserDefined,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct LocalIdentity {
    // 1. 核心凭证
    // Ed25519 公钥 (32 bytes)，作为本机在 P2P 网络中的唯一 ID
    pub public_key: PublicKey,

    // 私钥字节（当前为明文落盘，由 owner-only 文件权限保护）
    #[serde(alias = "encrypted_secret_key")]
    secret_key: Vec<u8>,

    // 2. 发现信息
    // 设备名称，如 "客厅的树莓派"
    pub display_name: String,
    // 备注名
    pub alia: String,
    // 设备类型：Desktop, Mobile, Headless (用于 UI 显示不同的图标)
    pub device_type: DeviceType,
    #[serde(default)]
    pub display_name_source: DisplayNameSource,
}

impl LocalIdentity {
    pub fn build(
        public_key: PublicKey,
        secret_key: Vec<u8>,
        display_name: String,
        alia: String,
        device_type: DeviceType,
    ) -> Self {
        LocalIdentity {
            public_key,
            secret_key,
            display_name,
            alia,
            device_type,
            display_name_source: DisplayNameSource::Bootstrap,
        }
    }
    pub fn secret_key(&self) -> SecretKey {
        let vec = self.secret_key.clone();
        let bytes: [u8; 32] = vec.try_into().expect("slice with incorrect length");
        SecretKey::from_bytes(&bytes)
    }

    /// 返回不含私钥的公开信息
    pub fn to_public_info(&self) -> LocalIdentityInfo {
        LocalIdentityInfo {
            public_key: self.public_key.to_string(),
            display_name: self.display_name.clone(),
            device_type: self.device_type.clone(),
        }
    }

    /// 更新显示名称
    pub fn set_display_name(&mut self, name: String) {
        self.display_name = name;
        self.display_name_source = DisplayNameSource::UserDefined;
    }

    pub fn set_bootstrap_display_name(&mut self, name: String) {
        self.display_name = name;
        self.display_name_source = DisplayNameSource::Bootstrap;
    }

    pub fn allows_bootstrap_override(&self) -> bool {
        self.display_name_source == DisplayNameSource::Bootstrap
    }
}

/// 本机身份的公开信息（不含私钥），用于前端展示
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalIdentityInfo {
    /// 公钥字符串形式
    pub public_key: String,
    /// 设备显示名称
    pub display_name: String,
    /// 设备类型
    pub device_type: DeviceType,
}

/// 直连地址
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct DirectAddress {
    /// 主机部分（纯 IP 或域名，不含端口）
    pub host: String,
    /// 对端实际端口
    pub port: u16,
    /// 是否由用户手动添加（vs mDNS 自动记录）
    pub manual: bool,
    /// Unix seconds of the last fresh observation; None denotes a legacy record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_observed_at: Option<u64>,
}

impl DirectAddress {
    /// Whether this automatic candidate has reached its seven-day retention limit.
    pub fn is_expired(&self, now_secs: u64) -> bool {
        !self.manual
            && self
                .last_observed_at
                .is_some_and(|seen| now_secs.saturating_sub(seen) >= 7 * 24 * 60 * 60)
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipConvergenceKind {
    AccessibleRelinquish,
    SingleSidedBoundNormalize,
    RevokeOutbound,
    BlockPeer,
    UnbindBound,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct InboundGrantTombstone {
    pub owner_endpoint_id: String,
    pub observed_grant_epoch: u64,
    pub operation_id: uuid::Uuid,
    pub kind: RelationshipConvergenceKind,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipConvergenceStatus {
    Pending,
    InFlight,
    Succeeded,
    Stale,
    Superseded,
    LocalOnlyTerminal,
    FailedRetryable,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct RelationshipConvergenceOperation {
    pub operation_id: uuid::Uuid,
    pub endpoint_id: String,
    pub kind: RelationshipConvergenceKind,
    pub observed_grant_epoch: Option<u64>,
    pub observed_trust_epoch: Option<u64>,
    pub observed_relationship_epoch: Option<u64>,
    pub status: RelationshipConvergenceStatus,
    pub attempts: u32,
    pub next_attempt_after_ms: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeCleanupDirection {
    Owner,
    Consumer,
    FullPeer,
    TransientConsumer,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeCleanupScope {
    Full,
    Delta,
    Transient,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeCleanupReason {
    OwnerGrantRevoked,
    ConsumerGrantLost,
    BoundUnbound,
    PeerBlocked,
    PermissionDowngraded,
    BoundNormalizePreserveOneSide,
    RemoteOfflineObserved,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeCleanupStatus {
    Pending,
    InFlight,
    Succeeded,
    Stale,
    Superseded,
    LocalOnlyTerminal,
    FailedRetryable,
}

impl RuntimeCleanupStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Stale | Self::Superseded | Self::LocalOnlyTerminal
        )
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeCleanupDestructiveEffect {
    RemoveSubscriptions,
    RemoveRelayGrants,
    CancelRangeReaders,
    ClearPartialCache,
    DropIncomingDeviceSessions,
    DropOutgoingDeviceSessions,
    ReleaseIncomingClaims,
    ReleaseOutgoingClaims,
    RemoveRemoteDevices,
    RevokeRemoteLibraryOrigins,
    ClearZones,
    BumpLyricsAuthEpoch,
    InvalidateCoverCache,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct RuntimeCleanupRemoteDeviceCursor {
    pub owner_epoch: u64,
    pub sequence: u64,
}

impl RuntimeCleanupRemoteDeviceCursor {
    pub fn is_newer_than(self, other: Self) -> bool {
        self.owner_epoch > other.owner_epoch
            || (self.owner_epoch == other.owner_epoch && self.sequence > other.sequence)
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct RuntimeCleanupIntent {
    pub cleanup_id: uuid::Uuid,
    pub endpoint_id: String,
    pub direction: RuntimeCleanupDirection,
    pub scope: RuntimeCleanupScope,
    pub reason: RuntimeCleanupReason,
    #[serde(default)]
    pub removed_permissions: Option<Permissions>,
    #[serde(default)]
    pub remove_subscriptions: bool,
    #[serde(default)]
    pub observed_grant_epoch: Option<u64>,
    #[serde(default)]
    pub observed_remote_permission_epoch: Option<u64>,
    #[serde(default)]
    pub observed_relationship_epoch: Option<u64>,
    #[serde(default)]
    pub observed_session_generation: Option<u64>,
    #[serde(default)]
    pub observed_remote_device_cursor: Option<RuntimeCleanupRemoteDeviceCursor>,
    #[serde(default)]
    pub observed_relay_permission_epoch: Option<u64>,
    #[serde(default)]
    pub observed_range_reader_generation: Option<u64>,
    #[serde(default)]
    pub reachability_observation_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub observed_offline_at_ms: Option<i64>,
    pub status: RuntimeCleanupStatus,
    pub attempts: u32,
    pub next_attempt_after_ms: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Debug, Serialize, Deserialize, Hash)]
pub enum RuntimeCleanupPriority {
    RemoteOfflineObserved,
    Delta,
    Full,
    BoundUnbound,
    PeerBlocked,
}

pub fn validate_runtime_cleanup_intent(intent: &RuntimeCleanupIntent) -> Result<()> {
    match intent.scope {
        RuntimeCleanupScope::Delta => {
            let Some(removed_permissions) = intent.removed_permissions else {
                return Err(anyhow!("delta runtime cleanup requires removed_permissions"));
            };
            if removed_permissions.is_empty() {
                return Err(anyhow!("delta runtime cleanup requires non-empty removed_permissions"));
            }
        }
        RuntimeCleanupScope::Full | RuntimeCleanupScope::Transient => {
            if intent.removed_permissions.is_some() {
                return Err(anyhow!("non-delta runtime cleanup must not carry removed_permissions"));
            }
        }
    }

    match intent.reason {
        RuntimeCleanupReason::PermissionDowngraded => {
            if intent.direction != RuntimeCleanupDirection::Owner || intent.scope != RuntimeCleanupScope::Delta {
                return Err(anyhow!("PermissionDowngraded cleanup must be owner-side delta"));
            }
        }
        RuntimeCleanupReason::BoundUnbound => {
            if intent.direction != RuntimeCleanupDirection::FullPeer || intent.scope != RuntimeCleanupScope::Full {
                return Err(anyhow!("BoundUnbound cleanup must be full peer cleanup"));
            }
            if intent.observed_relationship_epoch.is_none() {
                return Err(anyhow!("BoundUnbound cleanup requires observed_relationship_epoch"));
            }
        }
        RuntimeCleanupReason::RemoteOfflineObserved => {
            if intent.direction != RuntimeCleanupDirection::TransientConsumer
                || intent.scope != RuntimeCleanupScope::Transient
            {
                return Err(anyhow!(
                    "RemoteOfflineObserved cleanup must be transient consumer cleanup"
                ));
            }
        }
        RuntimeCleanupReason::ConsumerGrantLost => {
            if intent.direction != RuntimeCleanupDirection::Consumer || intent.scope != RuntimeCleanupScope::Full {
                return Err(anyhow!("ConsumerGrantLost cleanup must be consumer-side full cleanup"));
            }
        }
        RuntimeCleanupReason::OwnerGrantRevoked => {
            if intent.direction != RuntimeCleanupDirection::Owner || intent.scope != RuntimeCleanupScope::Full {
                return Err(anyhow!("OwnerGrantRevoked cleanup must be owner-side full cleanup"));
            }
        }
        RuntimeCleanupReason::PeerBlocked => {
            if intent.direction != RuntimeCleanupDirection::FullPeer || intent.scope != RuntimeCleanupScope::Full {
                return Err(anyhow!("PeerBlocked cleanup must be full peer cleanup"));
            }
            if intent.observed_relationship_epoch.is_none() {
                return Err(anyhow!("PeerBlocked cleanup requires observed_relationship_epoch"));
            }
        }
        RuntimeCleanupReason::BoundNormalizePreserveOneSide => {}
    }

    let relationship_full_peer_without_remote_epoch = matches!(
        intent.reason,
        RuntimeCleanupReason::PeerBlocked | RuntimeCleanupReason::BoundUnbound
    ) && intent.direction == RuntimeCleanupDirection::FullPeer
        && intent.scope == RuntimeCleanupScope::Full;

    if matches!(
        intent.direction,
        RuntimeCleanupDirection::Consumer | RuntimeCleanupDirection::FullPeer
    ) && intent.observed_remote_permission_epoch.is_none()
        && !relationship_full_peer_without_remote_epoch
    {
        return Err(anyhow!(
            "consumer-side runtime cleanup requires observed_remote_permission_epoch"
        ));
    }

    Ok(())
}

pub fn runtime_cleanup_priority(intent: &RuntimeCleanupIntent) -> RuntimeCleanupPriority {
    match intent.reason {
        RuntimeCleanupReason::PeerBlocked => RuntimeCleanupPriority::PeerBlocked,
        RuntimeCleanupReason::BoundUnbound => RuntimeCleanupPriority::BoundUnbound,
        RuntimeCleanupReason::RemoteOfflineObserved => RuntimeCleanupPriority::RemoteOfflineObserved,
        RuntimeCleanupReason::PermissionDowngraded | RuntimeCleanupReason::BoundNormalizePreserveOneSide
            if intent.scope == RuntimeCleanupScope::Delta =>
        {
            RuntimeCleanupPriority::Delta
        }
        _ => RuntimeCleanupPriority::Full,
    }
}

pub fn derive_runtime_cleanup_effects(intent: &RuntimeCleanupIntent) -> Result<Vec<RuntimeCleanupDestructiveEffect>> {
    validate_runtime_cleanup_intent(intent)?;

    let mut effects = Vec::new();
    match intent.scope {
        RuntimeCleanupScope::Full => {
            push_full_effects(intent.direction, intent.remove_subscriptions, &mut effects);
        }
        RuntimeCleanupScope::Delta => {
            let removed_permissions = intent
                .removed_permissions
                .expect("validated delta cleanup must have removed_permissions");
            push_delta_effects(intent.direction, removed_permissions, &mut effects);
        }
        RuntimeCleanupScope::Transient => {
            effects.extend([
                RuntimeCleanupDestructiveEffect::DropOutgoingDeviceSessions,
                RuntimeCleanupDestructiveEffect::ReleaseOutgoingClaims,
                RuntimeCleanupDestructiveEffect::RemoveRemoteDevices,
                RuntimeCleanupDestructiveEffect::CancelRangeReaders,
                RuntimeCleanupDestructiveEffect::ClearPartialCache,
            ]);
        }
    }

    dedup_runtime_cleanup_effects(&mut effects);
    Ok(effects)
}

fn push_full_effects(
    direction: RuntimeCleanupDirection,
    remove_subscriptions: bool,
    effects: &mut Vec<RuntimeCleanupDestructiveEffect>,
) {
    match direction {
        RuntimeCleanupDirection::Owner => push_owner_full_effects(remove_subscriptions, effects),
        RuntimeCleanupDirection::Consumer | RuntimeCleanupDirection::TransientConsumer => {
            push_consumer_full_effects(effects)
        }
        RuntimeCleanupDirection::FullPeer => {
            push_owner_full_effects(remove_subscriptions, effects);
            push_consumer_full_effects(effects);
        }
    }
}

fn push_owner_full_effects(remove_subscriptions: bool, effects: &mut Vec<RuntimeCleanupDestructiveEffect>) {
    if remove_subscriptions {
        effects.push(RuntimeCleanupDestructiveEffect::RemoveSubscriptions);
    }
    effects.extend([
        RuntimeCleanupDestructiveEffect::DropIncomingDeviceSessions,
        RuntimeCleanupDestructiveEffect::ReleaseIncomingClaims,
        RuntimeCleanupDestructiveEffect::RemoveRelayGrants,
        RuntimeCleanupDestructiveEffect::CancelRangeReaders,
        RuntimeCleanupDestructiveEffect::ClearPartialCache,
        RuntimeCleanupDestructiveEffect::BumpLyricsAuthEpoch,
        RuntimeCleanupDestructiveEffect::InvalidateCoverCache,
    ]);
}

fn push_consumer_full_effects(effects: &mut Vec<RuntimeCleanupDestructiveEffect>) {
    effects.extend([
        RuntimeCleanupDestructiveEffect::DropOutgoingDeviceSessions,
        RuntimeCleanupDestructiveEffect::ReleaseOutgoingClaims,
        RuntimeCleanupDestructiveEffect::RemoveRemoteDevices,
        RuntimeCleanupDestructiveEffect::RevokeRemoteLibraryOrigins,
        RuntimeCleanupDestructiveEffect::RemoveRelayGrants,
        RuntimeCleanupDestructiveEffect::CancelRangeReaders,
        RuntimeCleanupDestructiveEffect::ClearPartialCache,
        RuntimeCleanupDestructiveEffect::ClearZones,
        RuntimeCleanupDestructiveEffect::BumpLyricsAuthEpoch,
        RuntimeCleanupDestructiveEffect::InvalidateCoverCache,
    ]);
}

fn push_delta_effects(
    direction: RuntimeCleanupDirection,
    removed_permissions: Permissions,
    effects: &mut Vec<RuntimeCleanupDestructiveEffect>,
) {
    if removed_permissions.intersects(Permissions::LIB_READ_DETAIL) {
        effects.extend([
            RuntimeCleanupDestructiveEffect::BumpLyricsAuthEpoch,
            RuntimeCleanupDestructiveEffect::InvalidateCoverCache,
            RuntimeCleanupDestructiveEffect::CancelRangeReaders,
            RuntimeCleanupDestructiveEffect::ClearPartialCache,
        ]);
    }

    if removed_permissions.intersects(Permissions::LIB_READ_META)
        && matches!(
            direction,
            RuntimeCleanupDirection::Consumer
                | RuntimeCleanupDirection::TransientConsumer
                | RuntimeCleanupDirection::FullPeer
        )
    {
        effects.push(RuntimeCleanupDestructiveEffect::RevokeRemoteLibraryOrigins);
    }

    if removed_permissions.intersects(Permissions::LIB_STREAM_AUDIO) {
        effects.extend([
            RuntimeCleanupDestructiveEffect::RemoveRelayGrants,
            RuntimeCleanupDestructiveEffect::CancelRangeReaders,
            RuntimeCleanupDestructiveEffect::ClearPartialCache,
        ]);
    }

    if removed_permissions.intersects(Permissions::HW_OCCUPY | Permissions::HW_CONTROL) {
        match direction {
            RuntimeCleanupDirection::Owner => effects.extend([
                RuntimeCleanupDestructiveEffect::DropIncomingDeviceSessions,
                RuntimeCleanupDestructiveEffect::ReleaseIncomingClaims,
            ]),
            RuntimeCleanupDirection::Consumer | RuntimeCleanupDirection::TransientConsumer => effects.extend([
                RuntimeCleanupDestructiveEffect::DropOutgoingDeviceSessions,
                RuntimeCleanupDestructiveEffect::ReleaseOutgoingClaims,
                RuntimeCleanupDestructiveEffect::RemoveRemoteDevices,
            ]),
            RuntimeCleanupDirection::FullPeer => effects.extend([
                RuntimeCleanupDestructiveEffect::DropIncomingDeviceSessions,
                RuntimeCleanupDestructiveEffect::ReleaseIncomingClaims,
                RuntimeCleanupDestructiveEffect::DropOutgoingDeviceSessions,
                RuntimeCleanupDestructiveEffect::ReleaseOutgoingClaims,
                RuntimeCleanupDestructiveEffect::RemoveRemoteDevices,
            ]),
        }
    }

    if removed_permissions.intersects(Permissions::SYS_GROUPING) {
        effects.push(RuntimeCleanupDestructiveEffect::ClearZones);
    }
}

fn dedup_runtime_cleanup_effects(effects: &mut Vec<RuntimeCleanupDestructiveEffect>) {
    let mut deduped = Vec::with_capacity(effects.len());
    for effect in effects.drain(..) {
        if !deduped.contains(&effect) {
            deduped.push(effect);
        }
    }
    *effects = deduped;
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize, Hash)]
pub enum PeerRelationViewKind {
    BoundDevice,
    OutboundAuthorized,
    InboundAccessible,
    Unknown,
    Blocked,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct PeerRelationFacts {
    pub kinds: Vec<PeerRelationViewKind>,
    pub effective_outbound_permissions: Permissions,
    pub effective_remote_permissions: Option<Permissions>,
    pub trust_epoch: u64,
    pub grant_epoch: u64,
    pub remote_permission_epoch: Option<u64>,
    pub relationship_epoch: u64,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct PeerRelationshipView {
    pub endpoint_id: String,
    pub facts: PeerRelationFacts,
}

impl Default for PeerRelationFacts {
    fn default() -> Self {
        Self {
            kinds: vec![PeerRelationViewKind::Unknown],
            effective_outbound_permissions: Permissions::empty(),
            effective_remote_permissions: None,
            trust_epoch: 0,
            grant_epoch: 0,
            remote_permission_epoch: None,
            relationship_epoch: 0,
        }
    }
}

impl Default for PeerRelationshipView {
    fn default() -> Self {
        Self {
            endpoint_id: String::new(),
            facts: PeerRelationFacts::default(),
        }
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct PeerProfile {
    // 冗余存一份公钥
    pub public_key: PublicKey,
    pub display_name: String,
    pub alias: String,
    pub device_type: DeviceType,

    // --- 出站方向：本端对对方 ---
    #[serde(default)]
    pub outbound_trust: OutboundTrust,

    // 细粒度权限掩码 (Bitflags)
    pub permissions: Permissions,

    // 用户自定义权限覆盖（Tag 组合法生成后手动微调）
    #[serde(default)]
    pub custom_permissions: Option<Permissions>,

    /// 权限配置时选择的设备角色（用于前端展示）
    #[serde(default)]
    pub device_role: Option<DeviceRole>,

    /// 权限配置时选择的用户关系（用于前端展示）
    #[serde(default)]
    pub user_relation: Option<UserRelation>,

    // --- 入站方向：对方对本端 ---
    #[serde(default)]
    pub inbound_trust: InboundTrust,

    /// 对方上次握手时授予我们的有效权限
    #[serde(default)]
    pub remote_permissions: Option<Permissions>,

    // --- 缃戠粶淇℃伅 ---
    pub last_seen_ts: u64,

    /// 直连地址列表（手动添加或 mDNS 自动记录）
    #[serde(default)]
    pub direct_addresses: Vec<DirectAddress>,

    #[serde(default)]
    pub trust_epoch: u64,
    #[serde(default)]
    pub grant_epoch: u64,
    #[serde(default)]
    pub remote_permission_epoch: Option<u64>,
    #[serde(default)]
    pub relationship_epoch: u64,
    #[serde(default)]
    pub inbound_tombstones: Vec<InboundGrantTombstone>,
    #[serde(default)]
    pub relationship_operations: Vec<RelationshipConvergenceOperation>,
    #[serde(default)]
    pub runtime_cleanup_intents: Vec<RuntimeCleanupIntent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantEpochError {
    Exhausted,
}

impl std::fmt::Display for GrantEpochError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("grant epoch exhausted")
    }
}

impl std::error::Error for GrantEpochError {}

impl PeerProfile {
    pub fn checked_advance_grant_epoch(&mut self) -> Result<u64, GrantEpochError> {
        let next = self.grant_epoch.checked_add(1).ok_or(GrantEpochError::Exhausted)?;
        self.grant_epoch = next;
        Ok(next)
    }

    /// 计算本端授予对方的有效权限（基于出站信任）
    pub fn effective_permissions(&self, policy: &NetworkPolicy) -> Permissions {
        if self.outbound_trust == OutboundTrust::Blocked {
            return Permissions::empty();
        }
        match self.custom_permissions {
            Some(custom) => custom.normalize(),
            None => match self.outbound_trust {
                OutboundTrust::Bound => Permissions::all().normalize(),
                OutboundTrust::Authorized => self.permissions.normalize(),
                OutboundTrust::Unknown => policy.normalized_unknown_default_permissions(),
                OutboundTrust::Blocked => unreachable!(),
            },
        }
    }

    pub fn relationship_facts(&self, policy: &NetworkPolicy) -> PeerRelationFacts {
        let mut kinds = Vec::new();
        let blocked = self.outbound_trust == OutboundTrust::Blocked;
        let bound_device = self.outbound_trust == OutboundTrust::Bound && self.inbound_trust == InboundTrust::Bound;
        let inbound_suppressed = self.inbound_authorized_suppressed_by_tombstone();
        let single_sided_inbound_bound = matches!(
            (self.outbound_trust, self.inbound_trust),
            (OutboundTrust::Unknown, InboundTrust::Bound)
        );
        let single_sided_outbound_bound = matches!(
            (self.outbound_trust, self.inbound_trust),
            (OutboundTrust::Bound, InboundTrust::Unknown) | (OutboundTrust::Bound, InboundTrust::Authorized)
        );
        let inbound_accessible = self.inbound_trust == InboundTrust::Authorized
            && !inbound_suppressed
            && !single_sided_outbound_bound
            && !single_sided_inbound_bound;

        let effective_outbound_permissions = if blocked || single_sided_outbound_bound || single_sided_inbound_bound {
            Permissions::empty()
        } else if bound_device {
            Permissions::all().normalize()
        } else {
            match self.outbound_trust {
                OutboundTrust::Authorized => self.effective_permissions(policy),
                OutboundTrust::Unknown if self.inbound_trust == InboundTrust::Unknown => {
                    policy.normalized_unknown_default_permissions()
                }
                OutboundTrust::Unknown => Permissions::empty(),
                OutboundTrust::Bound | OutboundTrust::Blocked => Permissions::empty(),
            }
        };

        let effective_remote_permissions = if blocked || single_sided_outbound_bound || single_sided_inbound_bound {
            None
        } else if bound_device {
            Some(Permissions::all().normalize())
        } else if inbound_accessible {
            self.remote_permissions.map(Permissions::normalize)
        } else {
            None
        };

        if blocked {
            kinds.push(PeerRelationViewKind::Blocked);
        } else if bound_device {
            kinds.push(PeerRelationViewKind::BoundDevice);
        } else {
            if self.outbound_trust == OutboundTrust::Authorized {
                kinds.push(PeerRelationViewKind::OutboundAuthorized);
            }
            if inbound_accessible {
                kinds.push(PeerRelationViewKind::InboundAccessible);
            }
            if kinds.is_empty() {
                kinds.push(PeerRelationViewKind::Unknown);
            }
        }

        PeerRelationFacts {
            kinds,
            effective_outbound_permissions,
            effective_remote_permissions,
            trust_epoch: self.trust_epoch,
            grant_epoch: self.grant_epoch,
            remote_permission_epoch: self.remote_permission_epoch,
            relationship_epoch: self.relationship_epoch,
        }
    }

    fn inbound_authorized_suppressed_by_tombstone(&self) -> bool {
        let Some(remote_permission_epoch) = self.remote_permission_epoch else {
            return false;
        };
        let endpoint_id = self.public_key.to_string();
        self.inbound_tombstones.iter().any(|tombstone| {
            tombstone.owner_endpoint_id == endpoint_id && tombstone.observed_grant_epoch >= remote_permission_epoch
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn automatic_direct_address_expires_after_seven_days() {
        let address: super::DirectAddress =
            serde_json::from_str(r#"{"host":"192.0.2.1","port":12121,"manual":false,"last_observed_at":1000}"#)
                .unwrap();
        assert!(!address.is_expired(605799));
        assert!(address.is_expired(605800));
        assert!(!address.is_expired(999));
        let mut manual = address;
        manual.manual = true;
        assert!(!manual.is_expired(999999));
    }

    use super::{
        DeviceType, DisplayNameSource, InboundGrantTombstone, InboundTrust, LocalIdentity, OutboundTrust, PeerProfile,
        PeerRelationViewKind, RelationshipConvergenceKind, RuntimeCleanupDestructiveEffect, RuntimeCleanupDirection,
        RuntimeCleanupIntent, RuntimeCleanupReason, RuntimeCleanupRemoteDeviceCursor, RuntimeCleanupScope,
        RuntimeCleanupStatus, derive_runtime_cleanup_effects, validate_runtime_cleanup_intent,
    };
    use crate::structs::{network_policy::NetworkPolicy, permission::Permissions};
    use iroh::SecretKey;

    fn peer_with_relation(outbound_trust: OutboundTrust, inbound_trust: InboundTrust) -> PeerProfile {
        PeerProfile {
            public_key: SecretKey::generate().public(),
            display_name: "peer".to_string(),
            alias: String::new(),
            device_type: DeviceType::Desktop,
            outbound_trust,
            permissions: Permissions::LIB_READ_META,
            custom_permissions: None,
            device_role: None,
            user_relation: None,
            inbound_trust,
            remote_permissions: Some(Permissions::LIB_READ_META),
            last_seen_ts: 0,
            direct_addresses: Vec::new(),
            trust_epoch: 0,
            grant_epoch: 0,
            remote_permission_epoch: Some(1),
            relationship_epoch: 0,
            inbound_tombstones: Vec::new(),
            relationship_operations: Vec::new(),
            runtime_cleanup_intents: Vec::new(),
        }
    }

    #[test]
    fn peer_profile_exposes_checked_grant_epoch_advance() {
        let mut peer = peer_with_relation(OutboundTrust::Unknown, InboundTrust::Unknown);

        assert_eq!(peer.checked_advance_grant_epoch(), Ok(1));
    }

    fn runtime_intent(
        direction: RuntimeCleanupDirection,
        scope: RuntimeCleanupScope,
        reason: RuntimeCleanupReason,
        removed_permissions: Option<Permissions>,
    ) -> RuntimeCleanupIntent {
        RuntimeCleanupIntent {
            cleanup_id: uuid::Uuid::now_v7(),
            endpoint_id: "peer".to_string(),
            direction,
            scope,
            reason,
            removed_permissions,
            remove_subscriptions: false,
            observed_grant_epoch: Some(1),
            observed_remote_permission_epoch: Some(1),
            observed_relationship_epoch: Some(1),
            observed_session_generation: Some(1),
            observed_remote_device_cursor: Some(RuntimeCleanupRemoteDeviceCursor {
                owner_epoch: 1,
                sequence: 1,
            }),
            observed_relay_permission_epoch: Some(1),
            observed_range_reader_generation: Some(1),
            reachability_observation_id: None,
            observed_offline_at_ms: None,
            status: RuntimeCleanupStatus::Pending,
            attempts: 0,
            next_attempt_after_ms: 0,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn local_identity_build_marks_bootstrap_source() {
        let secret = SecretKey::generate();
        let identity = LocalIdentity::build(
            secret.public(),
            secret.to_bytes().to_vec(),
            "device".to_string(),
            String::new(),
            DeviceType::Desktop,
        );

        assert_eq!(identity.display_name_source, DisplayNameSource::Bootstrap);
    }

    #[test]
    fn startup_auto_detected_only_initializes_missing_identity() {
        let secret = SecretKey::generate();
        let mut identity = LocalIdentity::build(
            secret.public(),
            secret.to_bytes().to_vec(),
            "init".to_string(),
            String::new(),
            DeviceType::Desktop,
        );

        identity.set_display_name("manual".to_string());

        assert_eq!(identity.display_name_source, DisplayNameSource::UserDefined);
        assert!(!identity.allows_bootstrap_override());
    }

    #[test]
    fn set_display_name_promotes_source_to_user_defined() {
        let secret = SecretKey::generate();
        let mut identity = LocalIdentity::build(
            secret.public(),
            secret.to_bytes().to_vec(),
            "bootstrap".to_string(),
            String::new(),
            DeviceType::Desktop,
        );

        identity.set_display_name("manual".to_string());

        assert_eq!(identity.display_name, "manual");
        assert_eq!(identity.display_name_source, DisplayNameSource::UserDefined);
    }

    #[test]
    fn normalizer_keeps_authorized_authorized_as_dual_relation() {
        let peer = peer_with_relation(OutboundTrust::Authorized, InboundTrust::Authorized);
        let facts = peer.relationship_facts(&NetworkPolicy::default());

        assert!(facts.kinds.contains(&PeerRelationViewKind::OutboundAuthorized));
        assert!(facts.kinds.contains(&PeerRelationViewKind::InboundAccessible));
        assert_eq!(facts.effective_remote_permissions, Some(Permissions::LIB_READ_META));
    }

    #[test]
    fn authorized_effective_permissions_use_saved_peer_permissions_without_custom_override() {
        let mut peer = peer_with_relation(OutboundTrust::Authorized, InboundTrust::Unknown);
        peer.permissions = Permissions::LIB_READ_META;
        peer.custom_permissions = None;

        let effective = peer.effective_permissions(&NetworkPolicy::default());
        let facts = peer.relationship_facts(&NetworkPolicy::default());

        assert_eq!(effective, Permissions::LIB_READ_META);
        assert_eq!(facts.effective_outbound_permissions, Permissions::LIB_READ_META);
        assert!(!facts.effective_outbound_permissions.contains(Permissions::HW_ENUMERATE));
    }

    #[test]
    fn relationship_facts_unknown_inbound_bound_is_fail_closed() {
        let peer = peer_with_relation(OutboundTrust::Unknown, InboundTrust::Bound);
        let policy = NetworkPolicy::public_library();
        let facts = peer.relationship_facts(&policy);

        assert_eq!(facts.kinds, vec![PeerRelationViewKind::Unknown]);
        assert!(!facts.kinds.contains(&PeerRelationViewKind::BoundDevice));
        assert!(!facts.kinds.contains(&PeerRelationViewKind::InboundAccessible));
        assert!(facts.effective_outbound_permissions.is_empty());
        assert_eq!(facts.effective_remote_permissions, None);
    }

    #[test]
    fn relationship_facts_authorized_inbound_bound_keeps_outbound_authorized_only() {
        let policy = NetworkPolicy {
            unknown_default_permissions: Permissions::empty(),
            ..NetworkPolicy::default()
        };
        let peer = peer_with_relation(OutboundTrust::Authorized, InboundTrust::Bound);
        let facts = peer.relationship_facts(&policy);

        assert!(facts.kinds.contains(&PeerRelationViewKind::OutboundAuthorized));
        assert!(!facts.kinds.contains(&PeerRelationViewKind::BoundDevice));
        assert!(!facts.kinds.contains(&PeerRelationViewKind::InboundAccessible));
        assert!(
            facts
                .effective_outbound_permissions
                .contains(Permissions::LIB_READ_META)
        );
        assert!(facts.effective_remote_permissions.is_none());
    }

    #[test]
    fn relationship_facts_bound_unknown_is_fail_closed_before_normalization() {
        let peer = peer_with_relation(OutboundTrust::Bound, InboundTrust::Unknown);
        let facts = peer.relationship_facts(&NetworkPolicy::public_library());

        assert!(!facts.kinds.contains(&PeerRelationViewKind::BoundDevice));
        assert!(!facts.kinds.contains(&PeerRelationViewKind::InboundAccessible));
        assert!(facts.effective_outbound_permissions.is_empty());
        assert!(facts.effective_remote_permissions.is_none());
    }

    #[test]
    fn relationship_facts_bound_authorized_is_fail_closed_before_normalization() {
        let mut peer = peer_with_relation(OutboundTrust::Bound, InboundTrust::Authorized);
        peer.remote_permission_epoch = Some(7);
        let facts = peer.relationship_facts(&NetworkPolicy::public_library());

        assert!(!facts.kinds.contains(&PeerRelationViewKind::BoundDevice));
        assert!(!facts.kinds.contains(&PeerRelationViewKind::InboundAccessible));
        assert!(facts.effective_outbound_permissions.is_empty());
        assert!(facts.effective_remote_permissions.is_none());
        assert_eq!(facts.remote_permission_epoch, Some(7));
    }

    #[test]
    fn relationship_facts_unknown_authorized_is_accessible_after_normalization_without_outbound_public_default() {
        let peer = peer_with_relation(OutboundTrust::Unknown, InboundTrust::Authorized);
        let facts = peer.relationship_facts(&NetworkPolicy::public_library());

        assert!(facts.kinds.contains(&PeerRelationViewKind::InboundAccessible));
        assert!(!facts.kinds.contains(&PeerRelationViewKind::OutboundAuthorized));
        assert!(facts.effective_outbound_permissions.is_empty());
        assert_eq!(facts.effective_remote_permissions, Some(Permissions::LIB_READ_META));
    }

    #[test]
    fn blocked_tombstone_suppresses_inbound_authorized_until_unblocked_unknown() {
        let mut peer = peer_with_relation(OutboundTrust::Blocked, InboundTrust::Authorized);
        peer.remote_permission_epoch = Some(3);
        peer.inbound_tombstones.push(InboundGrantTombstone {
            owner_endpoint_id: peer.public_key.to_string(),
            observed_grant_epoch: 3,
            operation_id: uuid::Uuid::now_v7(),
            kind: RelationshipConvergenceKind::BlockPeer,
        });

        let facts = peer.relationship_facts(&NetworkPolicy::default());

        assert_eq!(facts.kinds, vec![PeerRelationViewKind::Blocked]);
        assert_eq!(facts.effective_remote_permissions, None);

        peer.outbound_trust = OutboundTrust::Unknown;
        let facts = peer.relationship_facts(&NetworkPolicy::default());
        assert_eq!(facts.kinds, vec![PeerRelationViewKind::Unknown]);
        assert_eq!(facts.effective_remote_permissions, None);
    }

    #[test]
    fn runtime_cleanup_validate_rejects_permission_downgrade_outside_owner_delta() {
        let intent = runtime_intent(
            RuntimeCleanupDirection::Consumer,
            RuntimeCleanupScope::Delta,
            RuntimeCleanupReason::PermissionDowngraded,
            Some(Permissions::LIB_READ_DETAIL),
        );

        assert!(validate_runtime_cleanup_intent(&intent).is_err());
    }

    #[test]
    fn runtime_cleanup_validate_allows_relationship_full_peer_without_remote_epoch() {
        for reason in [RuntimeCleanupReason::PeerBlocked, RuntimeCleanupReason::BoundUnbound] {
            let mut intent = runtime_intent(
                RuntimeCleanupDirection::FullPeer,
                RuntimeCleanupScope::Full,
                reason,
                None,
            );
            intent.observed_remote_permission_epoch = None;

            validate_runtime_cleanup_intent(&intent).expect("relationship full peer cleanup remains valid");
        }
    }

    #[test]
    fn runtime_cleanup_validate_requires_relationship_epoch_for_relationship_full_peer() {
        let mut intent = runtime_intent(
            RuntimeCleanupDirection::FullPeer,
            RuntimeCleanupScope::Full,
            RuntimeCleanupReason::BoundUnbound,
            None,
        );
        intent.observed_remote_permission_epoch = None;
        intent.observed_relationship_epoch = None;

        assert!(validate_runtime_cleanup_intent(&intent).is_err());
    }

    #[test]
    fn runtime_cleanup_validate_still_requires_remote_epoch_for_consumer_cleanup() {
        let mut consumer_full = runtime_intent(
            RuntimeCleanupDirection::Consumer,
            RuntimeCleanupScope::Full,
            RuntimeCleanupReason::ConsumerGrantLost,
            None,
        );
        consumer_full.observed_remote_permission_epoch = None;

        let mut consumer_delta = runtime_intent(
            RuntimeCleanupDirection::Consumer,
            RuntimeCleanupScope::Delta,
            RuntimeCleanupReason::BoundNormalizePreserveOneSide,
            Some(Permissions::LIB_READ_DETAIL),
        );
        consumer_delta.observed_remote_permission_epoch = None;

        assert!(validate_runtime_cleanup_intent(&consumer_full).is_err());
        assert!(validate_runtime_cleanup_intent(&consumer_delta).is_err());
    }

    #[test]
    fn runtime_cleanup_derive_lib_read_detail_invalidates_lyrics_and_cover() {
        let intent = runtime_intent(
            RuntimeCleanupDirection::Owner,
            RuntimeCleanupScope::Delta,
            RuntimeCleanupReason::PermissionDowngraded,
            Some(Permissions::LIB_READ_DETAIL),
        );

        let effects = derive_runtime_cleanup_effects(&intent).expect("derive effects");

        assert!(effects.contains(&RuntimeCleanupDestructiveEffect::BumpLyricsAuthEpoch));
        assert!(effects.contains(&RuntimeCleanupDestructiveEffect::InvalidateCoverCache));
    }

    #[test]
    fn runtime_cleanup_derive_lib_read_meta_consumer_delta_revokes_remote_origins() {
        for direction in [
            RuntimeCleanupDirection::Consumer,
            RuntimeCleanupDirection::TransientConsumer,
            RuntimeCleanupDirection::FullPeer,
        ] {
            let intent = runtime_intent(
                direction,
                RuntimeCleanupScope::Delta,
                RuntimeCleanupReason::BoundNormalizePreserveOneSide,
                Some(Permissions::LIB_READ_META),
            );

            let effects = derive_runtime_cleanup_effects(&intent).expect("derive effects");

            assert!(effects.contains(&RuntimeCleanupDestructiveEffect::RevokeRemoteLibraryOrigins));
        }
    }

    #[test]
    fn runtime_cleanup_derive_lib_read_meta_owner_delta_keeps_remote_origins() {
        let intent = runtime_intent(
            RuntimeCleanupDirection::Owner,
            RuntimeCleanupScope::Delta,
            RuntimeCleanupReason::PermissionDowngraded,
            Some(Permissions::LIB_READ_META),
        );

        let effects = derive_runtime_cleanup_effects(&intent).expect("derive effects");

        assert!(!effects.contains(&RuntimeCleanupDestructiveEffect::RevokeRemoteLibraryOrigins));
    }

    #[test]
    fn runtime_cleanup_derive_hw_consumer_delta_clears_outgoing_and_remote_snapshot() {
        let intent = runtime_intent(
            RuntimeCleanupDirection::Consumer,
            RuntimeCleanupScope::Delta,
            RuntimeCleanupReason::BoundNormalizePreserveOneSide,
            Some(Permissions::HW_OCCUPY | Permissions::HW_CONTROL),
        );

        let effects = derive_runtime_cleanup_effects(&intent).expect("derive effects");

        assert!(effects.contains(&RuntimeCleanupDestructiveEffect::DropOutgoingDeviceSessions));
        assert!(effects.contains(&RuntimeCleanupDestructiveEffect::ReleaseOutgoingClaims));
        assert!(effects.contains(&RuntimeCleanupDestructiveEffect::RemoveRemoteDevices));
        assert!(!effects.contains(&RuntimeCleanupDestructiveEffect::ReleaseIncomingClaims));
    }

    #[test]
    fn runtime_cleanup_derive_effects_excludes_notification_refresh_effects() {
        let intent = runtime_intent(
            RuntimeCleanupDirection::FullPeer,
            RuntimeCleanupScope::Full,
            RuntimeCleanupReason::PeerBlocked,
            None,
        );

        let effects = derive_runtime_cleanup_effects(&intent).expect("derive effects");

        assert!(effects.contains(&RuntimeCleanupDestructiveEffect::ClearZones));
        assert!(!effects.is_empty());
    }
}

/// Normalize an authenticated peer's name before publishing it to other consumers.
pub fn remote_identity_display_name(raw: &str, peer: Option<PublicKey>) -> String {
    let name = crate::user_text::sanitize_remote_identity_display_name(raw);
    if name.is_empty() {
        peer.map(|id| id.fmt_short().to_string()).unwrap_or_default()
    } else {
        name
    }
}

/// Local presentation only; IDs remain the authority for operations.
pub fn peer_display_name(peer: Option<&PeerProfile>, id: &str) -> String {
    peer.and_then(|peer| {
        if !peer.alias.is_empty() {
            Some(peer.alias.as_str())
        } else if !peer.display_name.is_empty() {
            Some(peer.display_name.as_str())
        } else {
            None
        }
    })
    .unwrap_or_else(|| id.get(..8).unwrap_or(id))
    .to_owned()
}

#[cfg(test)]
mod display_name_tests {
    use super::*;

    #[test]
    fn peer_display_name_falls_back_to_short_id() {
        let peer = SecretKey::generate().public();
        assert_eq!(
            remote_identity_display_name(" \u{202e}\n", Some(peer)),
            peer.fmt_short().to_string()
        );
        assert_eq!(peer_display_name(None, "0123456789abcdef"), "01234567");
        assert_eq!(peer_display_name(None, "peer"), "peer");
    }
}
