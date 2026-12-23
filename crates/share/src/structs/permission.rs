use bitflags::bitflags;
use serde::{Deserialize, Serialize};

// ==================================================================================
// 1. 核心位掩码定义 (Core Bitflags)
//    数据库存储和内部鉴权使用这个结构，占用空间仅 8 字节 (u64)。
// ==================================================================================

bitflags! {
    /// 权限位掩码
    /// 使用 u64 存储，支持最多 64 种不同的原子权限。
    #[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
    #[serde(transparent)] // JSON 默认沿用 bitflags 的文本格式。
    pub struct Permissions: u64 {
        // --- A. 库访问 (Library) ---
        /// 允许查看歌曲列表、专辑、艺术家等基础元数据
        const LIB_READ_META    = 1 << 0;
        /// 允许查看歌词、详细技术参数等扩展信息
        const LIB_READ_DETAIL  = 1 << 1;
        /// 允许播放音频流或下载原始文件 (涉及版权/流量)
        const LIB_STREAM_AUDIO = 1 << 2;
        /// 允许修改元数据、封面、歌单 (全局编辑)
        const LIB_WRITE_META   = 1 << 3;
        /// 允许删除物理文件 (破坏性操作)
        const LIB_DELETE_FILE  = 1 << 4;
        /// 允许查看私有数据 (如播放统计、文件绝对路径)
        const LIB_READ_PRIVATE = 1 << 5;
        /// 允许下载原始音频文件
        const LIB_DOWNLOAD_ORIGINAL   = 1 << 6;
        /// 允许下载转码版音频文件
        const LIB_DOWNLOAD_TRANSCODED = 1 << 7;

        /// 使用来源端在资源库中发布的音源。
        const AUDIO_SOURCE_READ = 1 << 8;

        // --- B. 播放控制 (Playback / Zone) ---
        /// 允许 播放/暂停/切歌/循环模式
        const ZONE_TRANSPORT   = 1 << 10;
        /// 允许 调整音量
        const ZONE_VOLUME      = 1 << 11;
        /// 允许 调整进度条 (Seek)
        const ZONE_SEEK        = 1 << 12;
        /// 允许 修改播放队列 (插队/清空)
        const ZONE_QUEUE_EDIT  = 1 << 13;
        /// Zone membership only. Never inherited from a pairing role.
        const ZONE_OVERLAY = 1 << 14;

        // --- C. 硬件管理 (Hardware) ---
        /// 允许 枚举/发现输出设备
        const HW_ENUMERATE     = 1 << 20;
        /// 允许 申请远端播放 session 并控制远端输出设备使用
        const HW_CONTROL       = 1 << 21;
        /// 允许 修改 DSP/输出高级设置
        const HW_CONFIG_DSP    = 1 << 22;
        /// 允许 请求/释放远端设备占用锁
        const HW_OCCUPY        = 1 << 23;

        // --- D. 系统管理 (System) ---
        /// 允许 将此设备与其他设备编组
        const SYS_GROUPING     = 1 << 30;
        /// 允许 修改信任列表/邀请用户
        const SYS_MANAGE_PEERS = 1 << 31;
    }
}

impl Permissions {
    /// 归一化权限层级，避免出现下层权限脱离上层单独存在的状态。
    pub fn normalize(mut self) -> Self {
        if !self.contains(Self::LIB_READ_META) {
            self.remove(
                Self::LIB_READ_DETAIL
                    | Self::LIB_STREAM_AUDIO
                    | Self::LIB_WRITE_META
                    | Self::LIB_READ_PRIVATE
                    | Self::LIB_DOWNLOAD_ORIGINAL
                    | Self::LIB_DOWNLOAD_TRANSCODED,
            );
        }

        if !self.contains(Self::LIB_READ_DETAIL) {
            self.remove(Self::LIB_READ_PRIVATE);
        }

        if !self.contains(Self::LIB_WRITE_META) {
            self.remove(Self::LIB_DELETE_FILE);
        }

        if !self.contains(Self::HW_ENUMERATE) {
            self.remove(Self::HW_CONTROL | Self::HW_CONFIG_DSP | Self::HW_OCCUPY);
        }

        if !self.contains(Self::HW_CONTROL) {
            self.remove(Self::HW_OCCUPY);
        }

        self
    }
}

// ==================================================================================
// 2. 前端交互元数据 (UI Metadata Schema)
//    用于生成前端的“权限设置表格”。
// ==================================================================================

/// 描述单个权限的元数据结构
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionDef {
    /// 唯一标识符 Key (对应 bitflags 的 const 名称)
    pub key: &'static str,
    /// 位于 u64 中的第几位 (0-63)，前端用于位运算
    pub bit_offset: u8,
    /// 分类名称 (用于 UI 分组，如 "Library", "Playback")
    pub category: &'static str,
    /// 显示名称 (Label)
    pub label: &'static str,
    /// 详细描述 (Tooltip/Description)
    pub description: &'static str,
    /// 依赖的权限 Key (可选)。
    /// 前端逻辑：如果依赖的权限未开启，则当前开关应置灰禁用。
    pub depends_on: Option<&'static str>,
}

/// 权限系统管理器
/// 包含静态方法用于获取定义
pub struct PermissionManager;

impl PermissionManager {
    /// 获取完整的权限定义列表 (Schema)
    /// 前端通常在初始化或打开设置页面时调用此接口。
    pub fn get_definitions() -> Vec<PermissionDef> {
        vec![
            // --- Library Group ---
            PermissionDef {
                key: "LIB_READ_META",
                bit_offset: 0,
                category: "曲库管理",
                label: "浏览曲库",
                description: "允许查看所有歌曲、专辑、艺术家的基础列表信息。",
                depends_on: None,
            },
            PermissionDef {
                key: "LIB_READ_DETAIL",
                bit_offset: 1,
                category: "曲库管理",
                label: "查看详情",
                description: "允许查看歌词、采样率、编码格式等详细信息。",
                depends_on: Some("LIB_READ_META"),
            },
            PermissionDef {
                key: "LIB_STREAM_AUDIO",
                bit_offset: 2,
                category: "曲库管理",
                label: "在线串流音频",
                description: "允许在线串流播放音频。关闭此项用户仅能浏览目录。",
                depends_on: Some("LIB_READ_META"),
            },
            PermissionDef {
                key: "LIB_WRITE_META",
                bit_offset: 3,
                category: "曲库管理",
                label: "编辑元数据",
                description: "允许修改歌曲信息、整理歌单。",
                depends_on: Some("LIB_READ_META"),
            },
            PermissionDef {
                key: "LIB_DELETE_FILE",
                bit_offset: 4,
                category: "曲库管理",
                label: "删除文件",
                description: "危险！允许从磁盘永久删除音乐文件。",
                depends_on: Some("LIB_WRITE_META"),
            },
            PermissionDef {
                key: "LIB_READ_PRIVATE",
                bit_offset: 5,
                category: "曲库管理",
                label: "读取私有信息",
                description: "查看歌曲的个人标记、评分、播放统计等私有数据。",
                depends_on: Some("LIB_READ_DETAIL"),
            },
            PermissionDef {
                key: "LIB_DOWNLOAD_ORIGINAL",
                bit_offset: 6,
                category: "曲库管理",
                label: "下载源文件",
                description: "允许下载原始音频文件。",
                depends_on: Some("LIB_READ_META"),
            },
            PermissionDef {
                key: "LIB_DOWNLOAD_TRANSCODED",
                bit_offset: 7,
                category: "曲库管理",
                label: "下载转码版",
                description: "允许下载转码版音频文件。",
                depends_on: Some("LIB_READ_META"),
            },
            PermissionDef {
                key: "AUDIO_SOURCE_READ",
                bit_offset: 8,
                category: "资源库",
                label: "使用共享音源",
                description: "在自己的区域播放对方分享的音源。",
                depends_on: None,
            },
            // --- Playback Group ---
            PermissionDef {
                key: "ZONE_TRANSPORT",
                bit_offset: 10,
                category: "播放控制",
                label: "播放操作",
                description: "允许暂停、继续、切换上一首/下一首。",
                depends_on: None,
            },
            PermissionDef {
                key: "ZONE_VOLUME",
                bit_offset: 11,
                category: "播放控制",
                label: "调节音量",
                description: "允许修改设备的主音量。",
                depends_on: None,
            },
            PermissionDef {
                key: "ZONE_SEEK",
                bit_offset: 12,
                category: "播放控制",
                label: "调整进度",
                description: "允许拖动进度条跳转播放位置。",
                depends_on: Some("ZONE_TRANSPORT"),
            },
            PermissionDef {
                key: "ZONE_QUEUE_EDIT",
                bit_offset: 13,
                category: "播放控制",
                label: "编辑播放队列",
                description: "添加、删除、重排播放队列中的曲目。",
                depends_on: Some("ZONE_TRANSPORT"),
            },
            // --- Hardware Group ---
            PermissionDef {
                key: "HW_ENUMERATE",
                bit_offset: 20,
                category: "硬件设置",
                label: "查看音频设备",
                description: "允许查看本机连接的声卡 DAC 列表。",
                depends_on: None,
            },
            PermissionDef {
                key: "HW_CONTROL",
                bit_offset: 21,
                category: "硬件设置",
                label: "控制音频设备",
                description: "允许申请远端音频设备的播放 session。",
                depends_on: Some("HW_ENUMERATE"),
            },
            PermissionDef {
                key: "HW_OCCUPY",
                bit_offset: 23,
                category: "硬件设置",
                label: "占用音频设备",
                description: "允许请求或释放远端设备的占用锁。",
                depends_on: Some("HW_CONTROL"),
            },
            PermissionDef {
                key: "HW_CONFIG_DSP",
                bit_offset: 22,
                category: "硬件设置",
                label: "DSP 与输出高级设置",
                description: "允许修改 EQ、输出链路等高级音频设置。",
                depends_on: Some("HW_ENUMERATE"),
            },
            // --- System Group ---
            PermissionDef {
                key: "SYS_GROUPING",
                bit_offset: 30,
                category: "系统管理",
                label: "加入播放分组",
                description: "允许对方将本机共享的音频设备加入其播放分组；同时需要控制音频设备权限。",
                depends_on: Some("HW_CONTROL"),
            },
            PermissionDef {
                key: "SYS_MANAGE_PEERS",
                bit_offset: 31,
                category: "系统管理",
                label: "用户管理",
                description: "允许邀请新用户或修改他人权限。",
                depends_on: None,
            },
        ]
    }

    /// 预设角色模板：访客 (只读)
    pub fn role_guest() -> Permissions {
        Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL | Permissions::LIB_STREAM_AUDIO
    }

    /// 预设角色模板：DJ (控制播放，不可删改)
    pub fn role_dj() -> Permissions {
        Self::role_guest()
            | Permissions::ZONE_TRANSPORT
            | Permissions::ZONE_VOLUME
            | Permissions::ZONE_SEEK
            | Permissions::ZONE_QUEUE_EDIT
            | Permissions::HW_ENUMERATE
    }

    /// 预设角色模板：协作者 (DJ + 硬件管理 + 分组)
    pub fn role_collaborator() -> Permissions {
        (Self::role_dj() | Permissions::HW_CONTROL | Permissions::SYS_GROUPING).normalize()
    }

    /// 预设角色模板：管理员 (全权)
    pub fn role_admin() -> Permissions {
        Permissions::all().normalize()
    }
}

// ==================================================================================
// 2.5. Tag 组合法（设备角色 × 用户关系）
// ==================================================================================

/// 设备角色：描述对方设备的用途定位
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum DeviceRole {
    /// 完整访问（所有权限池）
    Full,
    /// 仅曲库访问
    Library,
    /// 仅播放控制
    Player,
}

impl DeviceRole {
    /// 设备角色对应的基础权限池
    pub fn base_permissions(&self) -> Permissions {
        match self {
            Self::Full => Permissions::all(),
            Self::Library => {
                Permissions::LIB_READ_META
                    | Permissions::LIB_READ_DETAIL
                    | Permissions::LIB_STREAM_AUDIO
                    | Permissions::LIB_DOWNLOAD_ORIGINAL
                    | Permissions::LIB_DOWNLOAD_TRANSCODED
                    | Permissions::LIB_WRITE_META
                    | Permissions::LIB_DELETE_FILE
                    | Permissions::LIB_READ_PRIVATE
                    | Permissions::AUDIO_SOURCE_READ
            }
            Self::Player => {
                Permissions::ZONE_TRANSPORT
                    | Permissions::ZONE_VOLUME
                    | Permissions::ZONE_SEEK
                    | Permissions::ZONE_QUEUE_EDIT
                    | Permissions::HW_ENUMERATE
                    | Permissions::HW_CONTROL
                    | Permissions::HW_CONFIG_DSP
                    | Permissions::SYS_GROUPING
                    | Permissions::AUDIO_SOURCE_READ
            }
        }
    }
}

/// 用户关系：描述与对方的信任亲密度
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum UserRelation {
    /// 家人（高信任）
    Family,
    /// 朋友（中信任）
    Friend,
    /// 访客（低信任）
    Guest,
    /// 自定义（不裁剪，由用户手动设置 custom_permissions）
    Custom,
}

impl UserRelation {
    /// 用户关系对应的权限掩码
    pub fn permission_mask(&self) -> Permissions {
        match self {
            Self::Family => {
                Permissions::LIB_READ_META
                    | Permissions::LIB_READ_DETAIL
                    | Permissions::LIB_STREAM_AUDIO
                    | Permissions::LIB_DOWNLOAD_TRANSCODED
                    | Permissions::ZONE_TRANSPORT
                    | Permissions::ZONE_VOLUME
                    | Permissions::ZONE_SEEK
                    | Permissions::ZONE_QUEUE_EDIT
                    | Permissions::HW_ENUMERATE
                    | Permissions::HW_CONTROL
                    | Permissions::SYS_GROUPING
            }
            Self::Friend => {
                Permissions::LIB_READ_META
                    | Permissions::LIB_READ_DETAIL
                    | Permissions::LIB_STREAM_AUDIO
                    | Permissions::ZONE_TRANSPORT
                    | Permissions::ZONE_VOLUME
                    | Permissions::ZONE_SEEK
                    | Permissions::ZONE_QUEUE_EDIT
                    | Permissions::HW_ENUMERATE
            }
            Self::Guest => {
                Permissions::LIB_READ_META
                    | Permissions::LIB_READ_DETAIL
                    | Permissions::LIB_STREAM_AUDIO
                    | Permissions::ZONE_QUEUE_EDIT
            }
            Self::Custom => Permissions::all(), // 不裁剪
        }
    }
}

/// Tag 组合法计算最终权限：设备角色基础权限 ∩ 用户关系掩码
pub fn compute_tag_permissions(device_role: DeviceRole, relation: UserRelation) -> Permissions {
    (device_role.base_permissions() & relation.permission_mask()).normalize()
}

// ==================================================================================
// 3. 测试与使用示例
// ==================================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_serialization() {
        // 1. 测试将权限位掩码序列化/反序列化
        let my_perms = PermissionManager::role_dj();
        let json = serde_json::to_string(&my_perms).unwrap();

        // 2. 测试从 JSON 反序列化能还原
        let new_perms: Permissions = serde_json::from_str(&json).unwrap();
        assert_eq!(new_perms, my_perms);
        assert!(new_perms.contains(Permissions::ZONE_VOLUME));
        assert!(new_perms.contains(Permissions::HW_ENUMERATE));
    }

    #[test]
    fn test_schema_generation() {
        // 获取 UI 定义
        let defs = PermissionManager::get_definitions();

        // 打印 JSON 供检查 (这就 API 返回的数据)
        println!("{}", serde_json::to_string_pretty(&defs).unwrap());

        assert!(defs.len() > 0);
        assert_eq!(defs[0].key, "LIB_READ_META");
        assert_eq!(defs[0].bit_offset, 0);
    }

    #[test]
    fn test_logic_check() {
        let user_perms = PermissionManager::role_guest();

        // 检查是否有播放权限
        if user_perms.contains(Permissions::ZONE_TRANSPORT) {
            println!("User can play music");
        } else {
            println!("User CANNOT play music"); // Should print this
        }

        assert!(!user_perms.contains(Permissions::ZONE_TRANSPORT));
        assert!(user_perms.contains(Permissions::LIB_STREAM_AUDIO));
    }

    #[test]
    fn normalize_removes_hw_occupy_without_hw_control() {
        let perms = (Permissions::HW_ENUMERATE | Permissions::HW_OCCUPY).normalize();
        assert!(!perms.contains(Permissions::HW_OCCUPY));
    }

    #[test]
    fn normalize_removes_hardware_children_without_enumerate() {
        let perms = (Permissions::HW_CONTROL | Permissions::HW_CONFIG_DSP | Permissions::HW_OCCUPY).normalize();
        assert!(!perms.contains(Permissions::HW_CONTROL));
        assert!(!perms.contains(Permissions::HW_CONFIG_DSP));
        assert!(!perms.contains(Permissions::HW_OCCUPY));
    }

    #[test]
    fn normalize_removes_library_detail_and_stream_without_meta() {
        let perms = (Permissions::LIB_READ_DETAIL | Permissions::LIB_STREAM_AUDIO).normalize();

        assert!(!perms.contains(Permissions::LIB_READ_DETAIL));
        assert!(!perms.contains(Permissions::LIB_STREAM_AUDIO));
    }

    #[test]
    fn normalize_preserves_library_children_when_meta_is_present() {
        let perms =
            (Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL | Permissions::LIB_STREAM_AUDIO).normalize();

        assert!(perms.contains(Permissions::LIB_READ_META));
        assert!(perms.contains(Permissions::LIB_READ_DETAIL));
        assert!(perms.contains(Permissions::LIB_STREAM_AUDIO));
    }

    #[test]
    fn guest_relation_includes_stream_and_detail_for_shared_playback() {
        let perms = UserRelation::Guest.permission_mask();

        assert!(perms.contains(Permissions::LIB_READ_META));
        assert!(perms.contains(Permissions::LIB_STREAM_AUDIO));
        assert!(perms.contains(Permissions::LIB_READ_DETAIL));
    }

    #[test]
    fn guest_relation_permissions_stay_normalized_after_tag_projection() {
        let perms = compute_tag_permissions(DeviceRole::Full, UserRelation::Guest);

        assert!(perms.contains(Permissions::LIB_READ_META));
        assert!(perms.contains(Permissions::LIB_STREAM_AUDIO));
        assert!(perms.contains(Permissions::LIB_READ_DETAIL));
        assert!(perms.contains(Permissions::ZONE_QUEUE_EDIT));
        assert!(!perms.contains(Permissions::HW_CONTROL));
        assert_eq!(perms, UserRelation::Guest.permission_mask().normalize());
    }
}
