use std::{collections::HashMap, sync::Arc};

use tokio::sync::Mutex;

pub mod audio_format;
pub mod audio_input;
pub mod bootstrap;
pub mod catalog_metadata;
pub mod clock;
pub mod commercial_authorization;
pub mod device_sync_status;
pub mod emit;
pub mod filesystem;
pub mod identity;
pub mod invoke;
pub mod library;
pub mod lifecycle;
pub mod lyrics;
pub mod music;
pub mod music_list;
pub mod musiclist_display;
pub mod network_policy;
pub mod permission;
pub mod player_state;
pub mod playlist_order;
pub mod public_musiclist;
pub mod query;
pub mod request;
pub mod resource;
pub mod settings;
pub mod setup_state;
pub mod sharing;
pub mod spatial;
pub mod sync_types;
pub mod transport_profile;
pub mod user;
pub mod zone_control;

/// 已发现客户端的详细信息缓存
pub type DiscoveredClientInfos = Arc<Mutex<HashMap<iroh::PublicKey, invoke::DiscoveredClientInfo>>>;

pub mod external_source;
