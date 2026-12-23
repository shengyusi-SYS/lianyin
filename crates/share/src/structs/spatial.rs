use serde::{Deserialize, Serialize};

/// 3D 位置
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Position {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Position {
    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn zero() -> Self {
        Self::default()
    }

    pub fn forward() -> Self {
        Self::new(0.0, 0.0, -1.0)
    }

    pub fn up() -> Self {
        Self::new(0.0, 1.0, 0.0)
    }

    pub fn right() -> Self {
        Self::new(1.0, 0.0, 0.0)
    }

    pub fn distance_to(&self, other: &Position) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        (dx * dx + dy * dy + dz * dz).sqrt()
    }

    pub fn normalize(&self) -> Self {
        let len = (self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        if len > 0.0 {
            Self {
                x: self.x / len,
                y: self.y / len,
                z: self.z / len,
            }
        } else {
            *self
        }
    }
}

/// 朝向/坐标系
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Orientation {
    pub ahead: Position,
    pub up: Position,
}

impl Default for Orientation {
    fn default() -> Self {
        Self {
            ahead: Position::forward(),
            up: Position::up(),
        }
    }
}

/// 双耳效果参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BinauralParams {
    pub direction: Position,
    pub interpolation: HrtfInterpolation,
    pub spatial_blend: f32,
}

impl Default for BinauralParams {
    fn default() -> Self {
        Self {
            direction: Position::forward(),
            interpolation: HrtfInterpolation::Nearest,
            spatial_blend: 1.0,
        }
    }
}

/// HRTF 插值方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HrtfInterpolation {
    #[default]
    Nearest,
    Bilinear,
}

/// 距离衰减参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistanceAttenuationParams {
    pub min_distance: f32,
    pub max_distance: f32,
    pub rolloff_factor: f32,
}

impl Default for DistanceAttenuationParams {
    fn default() -> Self {
        Self {
            min_distance: 1.0,
            max_distance: 100.0,
            rolloff_factor: 1.0,
        }
    }
}

/// 指向性参数
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DirectivityParams {
    pub dipole_weight: f32,
    pub dipole_power: f32,
}

/// 房间参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomParameters {
    pub dimensions: Position,
    pub materials: RoomMaterials,
    pub reflection_enabled: bool,
}

impl Default for RoomParameters {
    fn default() -> Self {
        Self {
            dimensions: Position::new(10.0, 3.0, 10.0),
            materials: RoomMaterials::default(),
            reflection_enabled: false,
        }
    }
}

/// 房间材质（吸声系数 0.0 - 1.0）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomMaterials {
    pub wall: f32,
    pub ceiling: f32,
    pub floor: f32,
}

impl Default for RoomMaterials {
    fn default() -> Self {
        Self {
            wall: 0.5,
            ceiling: 0.5,
            floor: 0.5,
        }
    }
}

/// Ambisonics 编码参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmbisonicsEncodeParams {
    pub direction: Position,
    pub order: u32,
}

impl Default for AmbisonicsEncodeParams {
    fn default() -> Self {
        Self {
            direction: Position::forward(),
            order: 1,
        }
    }
}

/// Ambisonics 解码参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmbisonicsDecodeParams {
    pub order: u32,
    pub orientation: Orientation,
    pub binaural: bool,
    pub speaker_layout: SpeakerLayout,
}

impl Default for AmbisonicsDecodeParams {
    fn default() -> Self {
        Self {
            order: 1,
            orientation: Orientation::default(),
            binaural: true,
            speaker_layout: SpeakerLayout::Stereo,
        }
    }
}

/// 扬声器布局
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SpeakerLayout {
    Mono,
    Stereo,
    Quadraphonic,
    Surround51,
    Surround71,
    Custom(Vec<Position>),
}

impl Default for SpeakerLayout {
    fn default() -> Self {
        SpeakerLayout::Stereo
    }
}
