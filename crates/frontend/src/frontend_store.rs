//! 前端本地设置存储。
//!
//! 直接读取 `{data_dir}/config/frontend.json`，无需通过后端 Invoke/Emit。
//! 写入必须通过后端 Invoke，以避免绕过带副作用设置的事务边界。

use std::fs;
use std::path::PathBuf;

use bevy::prelude::*;
use lianyin_share::structs::settings::FrontendSettings;

/// 前端本地设置存储，持有 config 目录路径。
#[derive(Resource, Clone)]
pub struct FrontendStore {
    config_dir: PathBuf,
}

impl FrontendStore {
    /// 初始化存储（创建目录如不存在）。
    pub fn new() -> Self {
        let config_dir = lianyin_share::data_dir().join("config");
        Self::in_config_dir(config_dir)
    }

    pub(crate) fn in_config_dir(config_dir: PathBuf) -> Self {
        if let Err(e) = fs::create_dir_all(&config_dir) {
            tracing::error!(error = %e, "Failed to create config dir");
        }
        Self { config_dir }
    }

    /// 同步读取前端设置，文件不存在时返回默认值。
    pub fn load_settings(&self) -> FrontendSettings {
        let path = self.config_dir.join("frontend.json");
        match fs::read_to_string(&path) {
            Ok(data) => serde_json::from_str(&data).unwrap_or_default(),
            Err(_) => FrontendSettings::default(),
        }
    }
}
