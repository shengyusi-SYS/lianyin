//! Synthetic connection state for ordinary page previews.

use lianyin_share::{
    EndpointId,
    structs::{
        identity::{
            DeviceType, DirectAddress, InboundTrust, OutboundTrust, PeerRelationFacts, PeerRelationViewKind,
            PeerRelationshipView,
        },
        invoke::{
            DeviceZoneUsageScope, DiscoveredClientInfo, LocalAudioReceiver, LocalAudioReceiverInvoke,
            PairingSessionRef, PendingHwOccupyClaimInfo, PendingRequestInfo, PendingRequestKind, ReceiverAction,
        },
        music::MusicMeta,
        permission::{DeviceRole, Permissions, UserRelation},
        player_state::{
            AudioDeviceInfoSerializable, DeviceOccupancy, DeviceStatus, ExcludedDeviceInfo, ExclusionReason,
            LiveProgram, LocalShareIntent, PlaybackBackgroundIdentity, PlaybackPosition, PlaybackSourceProjection,
            PlaybackState, PlayerState, ZoneInfo, ZoneSyncSnapshot, ZoneSyncState, ZoneTransportPreference,
        },
        zone_control::{
            DeviceZoneUsage, JoinedZoneStatus, JoinedZoneTarget, ZoneCapabilities, ZoneClientMembership,
            ZoneJoinRequest, ZoneJoinStatus, ZoneMemberDetails, ZoneOverlay, ZoneSharedSnapshot, ZoneSummary,
            ZoneTarget,
        },
    },
};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
pub(super) struct OrdinaryConnection {
    pub local_id: String,
    pub local_name: String,
    #[serde(skip)]
    receivers: std::collections::HashSet<ZoneTarget>,
    #[serde(default)]
    pub inputs: lianyin_share::structs::audio_input::ZoneAudioInputs,
    #[serde(default)]
    pub can_stop_overlay: bool,
    #[serde(default)]
    pub assisted_activation: lianyin_share::structs::commercial_authorization::AssistedActivationView,
    #[serde(default)]
    pub pending_requests: Vec<PendingRequestInfo>,
    #[serde(default)]
    pub pending_read_results: std::collections::VecDeque<bool>,
    regions: Vec<Region>,
    peers: Vec<Peer>,
    outputs: Vec<Output>,
    pending_join_peer: String,
    #[serde(skip)]
    sent: Option<ZoneJoinRequest>,
    claim_peer: String,
    claim_name: String,
    claim_output: String,
}

#[derive(Deserialize)]
struct Region {
    id: String,
    name: String,
    #[serde(rename = "hostId")]
    host_id: Option<String>,
    reachable: bool,
    #[serde(default)]
    preparing: bool,
    sync: bool,
    #[serde(rename = "syncState")]
    sync_state: Option<String>,
    #[serde(rename = "maxDeviationMs")]
    max_deviation_ms: Option<u64>,
    outputs: Vec<Output>,
    preview: Preview,
    capabilities: Option<Capabilities>,
    #[serde(default)]
    clients: Vec<RegionClient>,
}

#[derive(Deserialize)]
struct RegionClient {
    endpoint_id: Option<String>,
    capabilities: Capabilities,
}

impl Region {
    fn members(&self) -> Vec<ZoneClientMembership> {
        self.clients
            .iter()
            .enumerate()
            .filter_map(|(index, client)| {
                let endpoint = client.endpoint_id.as_deref()?;
                Some(ZoneClientMembership {
                    endpoint_id: fixture_endpoint(endpoint).expect("validated fixture member"),
                    relationship_epoch: 1,
                    membership_id: Uuid::from_u128(300 + index as u128),
                    capabilities: client.capabilities.native(),
                })
            })
            .collect()
    }
}

#[derive(Deserialize)]
struct Preview {
    #[serde(rename = "trackIndex")]
    track_index: usize,
    playing: bool,
    progress: u64,
    volume: f32,
}

impl Preview {
    fn gain(&self) -> f32 {
        lianyin_share::volume::percent_to_gain(self.volume * 100.0)
    }
}

#[derive(Deserialize)]
struct Capabilities {
    transport: bool,
    volume: bool,
    seek: bool,
    queue: bool,
    #[serde(default)]
    overlay: bool,
}

impl Capabilities {
    fn native(&self) -> ZoneCapabilities {
        let mut permissions = Permissions::empty();
        for (enabled, bit) in [
            (self.transport, Permissions::ZONE_TRANSPORT),
            (self.volume, Permissions::ZONE_VOLUME),
            (self.seek, Permissions::ZONE_SEEK),
            (self.queue, Permissions::ZONE_QUEUE_EDIT),
            (self.overlay, Permissions::ZONE_OVERLAY),
        ] {
            if enabled {
                permissions |= bit;
            }
        }
        ZoneCapabilities::try_from(permissions).expect("only Zone action bits are present")
    }
}

#[derive(Deserialize)]
struct Output {
    id: String,
    name: String,
    #[serde(rename = "providerId")]
    provider_id: Option<String>,
    provider: String,
    status: String,
    #[serde(default)]
    shared: bool,
    occupied_by: Option<String>,
    connection: Option<String>,
    #[serde(rename = "playbackState")]
    playback_state: Option<String>,
    #[serde(default, rename = "participating")]
    participating: bool,
}

#[derive(Deserialize)]
struct Peer {
    #[serde(default)]
    nickname: String,
    id: String,
    name: String,
    kind: String,
    groups: Vec<String>,
    online: Option<bool>,
    #[serde(default)]
    addresses: Vec<std::net::SocketAddr>,
    #[serde(deserialize_with = "peer_permissions")]
    permissions: Permissions,
    granted_role: Option<DeviceRole>,
    granted_relation: Option<UserRelation>,
    #[serde(default, deserialize_with = "peer_permissions")]
    granted_permissions: Permissions,
}

fn peer_permissions<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Permissions, D::Error> {
    let mut granted = Permissions::empty();
    for key in Vec::<String>::deserialize(input)? {
        let name = key.replace('-', "_").to_ascii_uppercase();
        granted |= Permissions::from_name(&name)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown Web permission: {key}")))?;
    }
    // The Web device grant groups system grouping with hardware control.
    if granted.contains(Permissions::HW_CONTROL) {
        granted |= Permissions::SYS_GROUPING;
    }
    Ok(granted)
}

// The frozen Web bedroom ID is not a decodable Ed25519 point. Preserve
// its one synthetic identity everywhere with a fixed valid native surrogate.
// This mapping is confined to the fixture and recorded in the case manifest.
fn fixture_endpoint(id: &str) -> anyhow::Result<EndpointId> {
    let id = if id == "7fcfcd5945454545454545454545454545454545454545454545454545454545" {
        "7fcfcd5945454545454545454545454545454545454545454545454545454500"
    } else {
        id
    };
    Ok(id.parse()?)
}

fn zone_id(id: &str) -> &str {
    if id == "local" { "default" } else { id }
}

fn output_id(id: &str) -> &str {
    if id == "system" { "__default__" } else { id }
}

impl OrdinaryConnection {
    pub fn input_target(&self) -> Option<&ZoneTarget> {
        self.inputs
            .background
            .as_ref()
            .or(self.inputs.overlay.as_ref())?
            .target
            .as_ref()
    }

    // Reuse the reference track's artwork and timing, without attaching a catalog entry.
    pub fn project_input(&self, target: &ZoneTarget, player: &mut PlayerState) {
        let Some(input) = self
            .inputs
            .background
            .as_ref()
            .filter(|input| input.target.as_ref() == Some(target))
        else {
            return;
        };
        *player = PlayerState {
            zone_id: target.zone_id.clone(),
            control_authority_revision: player.control_authority_revision,
            playback_state: player.playback_state,
            playback_position: player.playback_position.take(),
            playback_input_id: player.playback_input_id,
            title: Some(input.title.clone()),
            cover_hash: player.cover_hash.take(),
            album: player.album.take(),
            volume: player.volume,
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Input { id: input.id },
                can_seek: false,
                live_program: Some(LiveProgram {
                    track_id: input.track_id,
                    title: player.title.take().unwrap_or_default(),
                    artist: player.artist.take(),
                }),
            }),
            ..Default::default()
        };
    }

    pub fn receiver(&mut self, args: LocalAudioReceiverInvoke) -> Option<LocalAudioReceiver> {
        let target = args.target;
        match args.action {
            ReceiverAction::Start => {
                self.receivers.insert(target.clone());
            }
            ReceiverAction::Stop => {
                self.receivers.remove(&target);
            }
            ReceiverAction::Status => {}
        }
        self.receivers.contains(&target).then(|| LocalAudioReceiver {
            token: format!("preview-{}", target.zone_id),
            url: "http://127.0.0.1:43127/v1".into(),
            target,
        })
    }

    pub fn pairing_request(
        &mut self,
        endpoint: &str,
        session: PairingSessionRef,
    ) -> Option<&mut lianyin_share::structs::invoke::PairingComparisonView> {
        self.pending_requests.iter_mut().find_map(|request| {
            if request.endpoint_id != endpoint || request.request_id != session.request_id {
                return None;
            }
            match &mut request.kind {
                PendingRequestKind::PairingInitiator {
                    pairing_session_id,
                    comparison,
                }
                | PendingRequestKind::PairingResponder {
                    pairing_session_id,
                    comparison,
                } if *pairing_session_id == session.pairing_session_id => Some(comparison),
                _ => None,
            }
        })
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        self.local_id.parse::<EndpointId>()?;
        for peer in &self.peers {
            fixture_endpoint(&peer.id)?;
        }
        for region in &self.regions {
            if let Some(host) = &region.host_id {
                fixture_endpoint(host)?;
            }
            for client in &region.clients {
                if let Some(endpoint) = &client.endpoint_id {
                    fixture_endpoint(endpoint)?;
                }
            }
        }
        Ok(())
    }

    fn target(&self, region: &Region) -> ZoneTarget {
        ZoneTarget {
            host_endpoint_id: fixture_endpoint(region.host_id.as_ref().unwrap_or(&self.local_id))
                .expect("connection fixture endpoint was validated before launch"),
            zone_id: zone_id(&region.id).into(),
        }
    }

    fn region(&self, target: &ZoneTarget) -> Option<&Region> {
        self.regions.iter().find(|region| self.target(region) == *target)
    }

    fn info(&self, region: &Region) -> ZoneInfo {
        ZoneInfo {
            id: zone_id(&region.id).into(),
            name: region.name.clone(),
            playback_state: if region.preview.playing {
                PlaybackState::Playing
            } else {
                PlaybackState::Paused
            },
            current_track: None,
            volume: region.preview.gain(),
            devices: region
                .outputs
                .iter()
                .map(|output| output_id(&output.id).into())
                .collect(),
            output_device_names: region
                .outputs
                .iter()
                .map(|output| (output_id(&output.id).into(), output.name.clone()))
                .collect(),
            sort_order: self
                .regions
                .iter()
                .position(|item| item.id == region.id)
                .unwrap_or_default() as u32,
        }
    }

    pub fn local_zones(&self) -> Vec<ZoneInfo> {
        self.regions
            .iter()
            .filter(|region| region.host_id.is_none())
            .map(|region| self.info(region))
            .collect()
    }

    pub fn device_usage(&self, device: &str, scope: DeviceZoneUsageScope) -> DeviceZoneUsage {
        let pending = if matches!(&scope, DeviceZoneUsageScope::Local) {
            self.joined().into_iter().map(|zone| zone.target).collect()
        } else {
            Vec::new()
        };
        let zones = self
            .regions
            .iter()
            .filter_map(|region| {
                let target = self.target(region);
                let included = match &scope {
                    DeviceZoneUsageScope::Local => region.host_id.is_none(),
                    DeviceZoneUsageScope::Joined(joined) => &target == joined,
                    DeviceZoneUsageScope::All => true,
                };
                (included && region.outputs.iter().any(|output| output_id(&output.id) == device)).then(|| ZoneSummary {
                    target,
                    name: region.name.clone(),
                })
            })
            .collect();
        DeviceZoneUsage {
            pending,
            zones,
            unavailable: false,
        }
    }

    pub fn joined(&self) -> Vec<JoinedZoneTarget> {
        self.regions
            .iter()
            .enumerate()
            .filter(|(_, region)| region.host_id.is_some())
            .map(|(index, region)| JoinedZoneTarget {
                target: self.target(region),
                name: region.name.clone(),
                relationship_epoch: 1,
                membership_id: Uuid::from_u128(100 + index as u128),
                status: JoinedZoneStatus::Joined,
            })
            .collect()
    }

    pub fn all_targets(&self) -> Vec<ZoneTarget> {
        self.regions.iter().map(|region| self.target(region)).collect()
    }

    pub fn is_preparing(&self, target: &ZoneTarget) -> bool {
        self.region(target).is_some_and(|region| region.preparing)
    }

    pub fn is_reachable(&self, target: &ZoneTarget) -> bool {
        self.region(target).is_some_and(|region| region.reachable)
    }

    pub fn sync(&self, target: &ZoneTarget) -> Option<ZoneSyncSnapshot> {
        let region = self.region(target)?;
        let transport_preference = if region.sync {
            ZoneTransportPreference::Pcm
        } else {
            ZoneTransportPreference::Raw
        };
        let mut snapshot = ZoneSyncSnapshot {
            zone_id: zone_id(&region.id).into(),
            snapshot_version: 1,
            transport_preference,
            source_preference: Default::default(),
            execution_active: region.outputs.iter().any(|output| output.participating),
            sync_state: match region.sync_state.as_deref() {
                Some("stable") => ZoneSyncState::Locked,
                Some("frozen") => ZoneSyncState::Frozen,
                Some("partial" | "stabilizing") => ZoneSyncState::Degraded,
                _ => ZoneSyncState::Disabled,
            },
            participants: region
                .outputs
                .iter()
                .filter(|output| output.participating)
                .map(|output| output_id(&output.id).into())
                .collect(),
            max_deviation_ms: region.max_deviation_ms,
            ..Default::default()
        };
        for item in &region.outputs {
            let output = self
                .outputs
                .iter()
                .find(|candidate| candidate.id == item.id)
                .unwrap_or(item);
            let id = output_id(&output.id).into();
            let reason = if output.status != "ready" {
                ExclusionReason::Unavailable
            } else if region.host_id.is_none() && output.occupied_by.is_some() {
                ExclusionReason::OccupiedOther
            } else {
                snapshot.capability.eligible_device_ids.push(id);
                continue;
            };
            snapshot.excluded_devices.push(ExcludedDeviceInfo::new(id, reason));
        }
        Some(snapshot)
    }

    fn capabilities(&self, region: &Region) -> ZoneCapabilities {
        region
            .capabilities
            .as_ref()
            .map_or(ZoneCapabilities::ALL, Capabilities::native)
    }

    pub fn snapshot(
        &self,
        target: &ZoneTarget,
        mut base: ZoneSharedSnapshot,
        tracks: &[MusicMeta],
    ) -> Option<ZoneSharedSnapshot> {
        let region = self.region(target)?;
        let info = self.info(region);
        base.name = region.name.clone();
        base.sync = self.sync(target)?;
        base.devices = info.devices;
        base.output_device_names = info.output_device_names;
        base.caller_capabilities = self.capabilities(region);
        base.members = region.members();
        if region.host_id.is_some() {
            let membership = self.joined().into_iter().find(|entry| entry.target == *target)?;
            base.members.push(ZoneClientMembership {
                endpoint_id: self.local_id.parse().ok()?,
                relationship_epoch: 1,
                membership_id: membership.membership_id,
                capabilities: base.caller_capabilities,
            });
        }
        // Only the source zone owns the fixture's active player and queues.
        // Other local zones have their own preview, just like joined zones.
        if base.target != *target {
            base.target = target.clone();
            base.workspace.target = target.clone();
            base.workspace.queues.clear();
            base.queues.clear();
            base.player = PlayerState::new().with_zone_id(target.zone_id.clone());
            base.player.volume = Some(info.volume);
            base.player.playback_state = Some(info.playback_state);
            if let Some(track) = tracks.get(region.preview.track_index) {
                base.player = base.player.with_music(track);
                base.player.playback_position = Some(PlaybackPosition {
                    current_ms: region.preview.progress * 1000,
                    total_ms: track.duration_ms as u64,
                    ..Default::default()
                });
            }
            self.project_input(target, &mut base.player);
            base.overlay = self
                .inputs
                .overlay
                .as_ref()
                .filter(|input| input.target.as_ref() == Some(target))
                .map(|input| ZoneOverlay {
                    id: input.id,
                    title: input.title.clone(),
                    can_stop: self.can_stop_overlay,
                });
        }
        base.playback_intent = info.playback_state;
        Some(base)
    }

    pub fn details(&self, target: &ZoneTarget) -> Option<ZoneMemberDetails> {
        let region = self.region(target)?;
        let info = self.info(region);
        Some(ZoneMemberDetails {
            target: target.clone(),
            revision: 1,
            output_device_names: info.output_device_names.clone(),
            output_levels: Default::default(),
            output_channels: Default::default(),
            info,
            members: region.members(),
            joins: self
                .pending_joins()
                .into_iter()
                .filter(|request| request.target == *target)
                .collect(),
        })
    }

    pub fn send_invitation(
        &mut self,
        args: lianyin_share::structs::invoke::InviteZoneClientInvoke,
    ) -> anyhow::Result<ZoneJoinRequest> {
        let region = self
            .region(&args.target)
            .ok_or_else(|| anyhow::anyhow!("unknown fixture zone"))?;
        let request = ZoneJoinRequest {
            request_id: Uuid::from_u128(203),
            invitation: true,
            target: args.target,
            zone_name: region.name.clone(),
            client_endpoint_id: args.client_endpoint_id,
            initial_capabilities: args.initial_capabilities,
            output: None,
            host_consented: true,
            client_consented: false,
            status: ZoneJoinStatus::AwaitingConsent,
            output_result: None,
        };
        self.sent = Some(request.clone());
        Ok(request)
    }

    pub fn pending_joins(&self) -> Vec<ZoneJoinRequest> {
        if std::env::var("LIANYIN_UI_FIXTURE_PROFILE").as_deref() == Ok("zone-invitation") {
            return vec![ZoneJoinRequest {
                request_id: Uuid::from_u128(202),
                invitation: true,
                target: ZoneTarget {
                    host_endpoint_id: self.pending_join_peer.parse().unwrap(),
                    zone_id: "preview".into(),
                },
                zone_name: "试听区".into(),
                client_endpoint_id: self.local_id.parse().unwrap(),
                initial_capabilities: Capabilities {
                    transport: true,
                    volume: true,
                    seek: true,
                    queue: false,
                    overlay: false,
                }
                .native(),
                output: None,
                host_consented: true,
                client_consented: false,
                status: ZoneJoinStatus::AwaitingConsent,
                output_result: None,
            }];
        }
        let waiting_for_peer = std::env::var_os("LIANYIN_UI_FIXTURE_JOIN_WAITING_PEER").is_some();
        let target = self
            .regions
            .iter()
            .find(|region| region.id == "study")
            .map(|region| self.target(region));
        target
            .into_iter()
            .map(|target| ZoneJoinRequest {
                invitation: false,
                initial_capabilities: Default::default(),
                request_id: Uuid::from_u128(200),
                target,
                zone_name: "书房".into(),
                client_endpoint_id: self
                    .pending_join_peer
                    .parse()
                    .expect("sample study peer is a validated endpoint"),
                output: None,
                host_consented: waiting_for_peer,
                client_consented: !waiting_for_peer,
                status: ZoneJoinStatus::AwaitingConsent,
                output_result: None,
            })
            .chain(self.sent.clone())
            .collect()
    }

    pub fn claims(&self) -> Vec<PendingHwOccupyClaimInfo> {
        vec![PendingHwOccupyClaimInfo {
            request_id: Uuid::from_u128(201),
            requester_endpoint_id: self.claim_peer.clone(),
            requester_name: self.claim_name.clone(),
            device_id: self.claim_output.clone(),
            device_name: self
                .outputs
                .iter()
                .find(|output| output.id == self.claim_output)
                .map(|output| output.name.clone())
                .unwrap_or_default(),
            device_instance_id: None,
            created_at_ms: 1,
            expires_at_ms: i64::MAX,
        }]
    }

    pub fn rename_peer(&mut self, endpoint: &str, nickname: String) -> anyhow::Result<()> {
        let target: EndpointId = endpoint.parse()?;
        let peer = self
            .peers
            .iter_mut()
            .find(|p| fixture_endpoint(&p.id).ok() == Some(target))
            .ok_or_else(|| anyhow::anyhow!("unknown fixture peer"))?;
        peer.nickname = nickname;
        Ok(())
    }

    pub fn clients(&self) -> Vec<DiscoveredClientInfo> {
        self.peers.iter().map(|peer| {
            let has = |group: &str| peer.groups.iter().any(|item| item == group);
            let permissions = if has("bound") { Permissions::all().normalize() } else { peer.permissions };
            let granted = if has("bound") { Permissions::all().normalize() } else { peer.granted_permissions };
            let endpoint = fixture_endpoint(&peer.id).expect("sample peer was validated before launch").to_string();
            let kinds = peer.groups.iter().map(|group| match group.as_str() {
                "bound" => PeerRelationViewKind::BoundDevice, "trusted" => PeerRelationViewKind::OutboundAuthorized,
                "accessible" => PeerRelationViewKind::InboundAccessible, "blocked" => PeerRelationViewKind::Blocked,
                _ => PeerRelationViewKind::Unknown,
            }).collect();
            serde_json::from_value(serde_json::json!({
                "endpoint_id":endpoint,"display_name":peer.name,"nickname":peer.nickname,
                "device_type":match peer.kind.as_str() { "mobile"=>DeviceType::Mobile, "service"=>DeviceType::HeadlessService, _=>DeviceType::Desktop },
                "is_reachable":peer.online != Some(false),
                "direct_addresses":peer.addresses.iter().map(|address| DirectAddress {
                    host: address.ip().to_string(), port: address.port(), manual: true, last_observed_at: None,
                }).collect::<Vec<_>>(),
                "outbound_trust":if has("bound") { OutboundTrust::Bound } else if has("blocked") { OutboundTrust::Blocked }
                    else if has("trusted") { OutboundTrust::Authorized } else { OutboundTrust::Unknown },
                "inbound_trust":if has("bound") { InboundTrust::Bound } else if has("accessible") { InboundTrust::Authorized } else { InboundTrust::Unknown },
                "remote_permissions":permissions,
                "granted_role":peer.granted_role,"granted_relation":peer.granted_relation,"granted_permissions":granted,
                "relationship_view":PeerRelationshipView { endpoint_id:endpoint.clone(), facts:PeerRelationFacts {
                    kinds, effective_remote_permissions:Some(permissions), effective_outbound_permissions:granted,
                    relationship_epoch:1, ..Default::default()
                } }
            })).expect("fixture client uses current typed DTO serialization")
        }).collect()
    }

    pub fn outputs(&self) -> Vec<AudioDeviceInfoSerializable> {
        self.outputs.iter().map(|output| {
            let region = self.regions.iter().find(|region| region.outputs.iter().any(|item| item.id == output.id));
            let occupancy = if let Some(name) = &output.occupied_by {
                DeviceOccupancy::OccupiedOther {
                    owner_endpoint:self.claim_peer.parse().expect("claim peer is a validated sample endpoint"),
                    owner_display_name:name.clone(), claim_request_id:None, claimed_at_ms:None,
                }
            } else { DeviceOccupancy::Free };
            serde_json::from_value(serde_json::json!({
                "id":output_id(&output.id),"name":output.name,"device_type":"speaker", "sample_rate":null,"channels":null,
                "is_default":output.id=="system","enabled":true,
                "status": match (output.connection.as_deref(), output.status.as_str(), output.playback_state.as_deref()) {
                    (Some("opening"), _, _) => DeviceStatus::Opening,
                    (Some("recovering"), _, _) => DeviceStatus::Recovering,
                    (Some("error"), _, _) => DeviceStatus::Error,
                    (_, "ready", Some("connected")) => DeviceStatus::Connected,
                    (_, "ready", Some("playing")) => DeviceStatus::Playing,
                    (_, "ready", _) => DeviceStatus::Ready,
                    _ => DeviceStatus::Disconnected,
                },
                "current_zone_id":region.map(|region|zone_id(&region.id)).unwrap_or("default"),
                "endpoint_id":output.provider_id,"client_name":output.provider,
                "candidate_online":true,"owner_epoch":1,"occupancy":occupancy,
                "share_intent":if output.shared { LocalShareIntent::Shared } else { LocalShareIntent::Private },
            })).expect("fixture output uses current typed DTO serialization")
        }).collect()
    }
}
