//! # Filesystem 模块
//!
//! 提供跨平台的文件系统浏览功能。
//!
//! ## 方法列表
//!
//! - [`Handler::list_directory`] - 列出指定目录下的条目
//! - [`Handler::get_storage_roots`] - 获取平台存储根目录列表

use std::path::Path;
#[cfg(target_os = "android")]
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    filesystem::{FsEntry, StorageRoot, StorageRootKind},
    invoke::{GetStorageRootsReturn, ListDirectoryInvoke, ListDirectoryReturn},
};
use tracing::debug;

use super::Handler;

#[cfg(target_os = "android")]
pub(crate) fn primary_android_shared_storage_root() -> PathBuf {
    PathBuf::from("/storage/emulated/0")
}

impl Handler {
    /// 列出指定目录下的条目
    ///
    /// 返回目录中的所有文件和子文件夹，按类型（目录优先）+ 名称排序。
    /// 隐藏文件（以 `.` 开头的）会被过滤。
    pub async fn list_directory(&self, params: ListDirectoryInvoke) -> Result<ListDirectoryReturn> {
        let path = Path::new(&params.path);

        if !path.exists() {
            return Err(anyhow!("路径不存在: {}", params.path));
        }
        if !path.is_dir() {
            return Err(anyhow!("不是目录: {}", params.path));
        }

        let canonical = dunce::simplified(path);
        let current_path = canonical.to_string_lossy().to_string();
        let parent_path = canonical.parent().map(|p| p.to_string_lossy().to_string());

        let mut entries = Vec::new();

        let read_dir = std::fs::read_dir(canonical).map_err(|e| anyhow!("无法读取目录 {}: {}", current_path, e))?;

        for entry in read_dir {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };

            let name = entry.file_name().to_string_lossy().to_string();

            // 过滤隐藏文件
            if name.starts_with('.') {
                continue;
            }

            let metadata = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };

            let entry_path_buf = entry.path();
            let entry_path = dunce::simplified(&entry_path_buf);
            let is_dir = metadata.is_dir();
            let size = if is_dir { 0 } else { metadata.len() };
            let modified = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);

            entries.push(FsEntry {
                name,
                path: entry_path.to_string_lossy().to_string(),
                is_dir,
                size,
                modified,
            });
        }

        // 目录优先，然后按名称排序
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        debug!(count = entries.len(), "Listed directory");

        let library_membership = params
            .check_library_membership
            .then(|| crate::library_path::is_registered_library_directory(canonical, &self.db))
            .and_then(|result| match result {
                Ok(registered) => Some(registered),
                Err(error) => {
                    tracing::warn!(error = %error, "Could not check directory membership in the local music library");
                    None
                }
            });

        Ok(ListDirectoryReturn {
            current_path,
            parent_path,
            entries,
            library_membership,
        })
    }

    /// 获取平台存储根目录列表
    ///
    /// 根据运行平台返回合适的根目录：
    /// - Android: `/storage/emulated/0`（内部存储）
    /// - macOS/Linux: 用户主目录、根目录
    /// - Windows: 各盘符根目录
    pub async fn get_storage_roots(&self) -> Result<GetStorageRootsReturn> {
        let mut roots = Vec::new();

        #[cfg(target_os = "ios")]
        roots.push(StorageRoot {
            name: "应用音乐".to_string(),
            kind: Some(StorageRootKind::AppMusic),
            path: lianyin_share::ios_media_dir()?.to_string_lossy().into_owned(),
        });

        #[cfg(target_os = "android")]
        {
            // Android 内部存储
            let internal = primary_android_shared_storage_root();
            if internal.exists() {
                roots.push(StorageRoot {
                    name: "内部存储".to_string(),
                    kind: Some(StorageRootKind::InternalStorage),
                    path: internal.to_string_lossy().to_string(),
                });
            }

            // 检查 SD 卡等外部存储
            let storage_dir = Path::new("/storage");
            if let Ok(entries) = std::fs::read_dir(storage_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name == "emulated" || name == "self" || name.starts_with('.') {
                        continue;
                    }
                    let path = entry.path();
                    if path.is_dir() {
                        roots.push(StorageRoot {
                            name: format!("SD 卡 ({})", name),
                            kind: Some(StorageRootKind::Volume),
                            path: path.to_string_lossy().to_string(),
                        });
                    }
                }
            }
        }

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            // 用户主目录
            if let Some(home) = dirs::home_dir() {
                roots.push(StorageRoot {
                    name: "主目录".to_string(),
                    kind: Some(StorageRootKind::Home),
                    path: home.to_string_lossy().to_string(),
                });

                // 常见音乐目录
                let music_dir = home.join("Music");
                if music_dir.exists() {
                    roots.push(StorageRoot {
                        name: "音乐".to_string(),
                        kind: Some(StorageRootKind::Music),
                        path: music_dir.to_string_lossy().to_string(),
                    });
                }

                let downloads_dir = home.join("Downloads");
                if downloads_dir.exists() {
                    roots.push(StorageRoot {
                        name: "下载".to_string(),
                        kind: Some(StorageRootKind::Downloads),
                        path: downloads_dir.to_string_lossy().to_string(),
                    });
                }
            }

            // macOS/Linux 根目录
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            {
                roots.push(StorageRoot {
                    name: "根目录".to_string(),
                    kind: Some(StorageRootKind::FileSystem),
                    path: "/".to_string(),
                });
            }

            // Windows 盘符
            #[cfg(target_os = "windows")]
            {
                for letter in b'A'..=b'Z' {
                    let drive = format!("{}:\\", letter as char);
                    if Path::new(&drive).exists() {
                        roots.push(StorageRoot {
                            name: format!("{} 盘", letter as char),
                            kind: Some(StorageRootKind::Volume),
                            path: drive,
                        });
                    }
                }
            }
        }

        debug!(count = roots.len(), "Storage roots");
        Ok(roots)
    }
}
