//! 文件系统相关数据结构
//!
//! 提供跨平台的目录浏览功能所需的数据结构。

use std::path::Path;

use serde::{Deserialize, Serialize};

/// 路径浏览器的选择模式
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum BrowserSelectionMode {
    /// 仅允许选择目录
    Directory,
    /// 允许选择文件
    File,
}

/// 路径浏览器的文件过滤器
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserFilter {
    /// 允许的文件扩展名（不区分大小写，可带或不带 `.`）
    pub allowed_extensions: Vec<String>,
}

impl BrowserFilter {
    pub fn allows_path(&self, path: &str) -> bool {
        if self.allowed_extensions.is_empty() {
            return true;
        }

        let Some(extension) = Path::new(path).extension().and_then(|ext| ext.to_str()) else {
            return false;
        };

        self.allowed_extensions
            .iter()
            .map(|allowed| allowed.trim_start_matches('.'))
            .any(|allowed| extension.eq_ignore_ascii_case(allowed))
    }
}

/// 目录条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsEntry {
    /// 条目名称
    pub name: String,
    /// 完整路径
    pub path: String,
    /// 是否为目录
    pub is_dir: bool,
    /// 文件大小（字节），目录为 0
    pub size: u64,
    /// 最后修改时间戳（秒）
    pub modified: u64,
}

/// 系统根的用途，供路径浏览器用当前语言显示名称。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageRootKind {
    Home,
    Music,
    Downloads,
    FileSystem,
    AppMusic,
    InternalStorage,
    /// 挂载卷或 Windows 盘符，界面使用路径携带的标识。
    Volume,
    #[serde(other)]
    Other,
}

/// 存储根目录信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageRoot {
    /// 显示名称
    pub name: String,
    /// 根路径
    pub path: String,
    /// 缺少分类时，消费者直接显示 name。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<StorageRootKind>,
}

#[cfg(test)]
mod tests {
    use super::BrowserFilter;

    #[test]
    fn browser_filter_matches_extensions_case_insensitively() {
        let filter = BrowserFilter {
            allowed_extensions: vec!["m3u".to_string(), ".m3u8".to_string()],
        };

        assert!(filter.allows_path("/tmp/demo.M3U"));
        assert!(filter.allows_path("/tmp/demo.m3u8"));
        assert!(!filter.allows_path("/tmp/demo.pls"));
    }

    #[test]
    fn browser_filter_rejects_files_without_extension() {
        let filter = BrowserFilter {
            allowed_extensions: vec!["m3u".to_string()],
        };

        assert!(!filter.allows_path("/tmp/demo"));
    }
}
