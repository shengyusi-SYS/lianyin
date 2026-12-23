use bevy::prelude::*;
use bevy::{
    asset::AssetPath,
    render::render_resource::{AsBindGroup, ShaderType},
    shader::ShaderRef,
};

pub(super) const SHADER_DIR: &str = "player/shaders";

fn player_shader(name: &str) -> ShaderRef {
    AssetPath::from(std::path::Path::new(SHADER_DIR).join(name)).into()
}

// Screen-space materials implement their own appearance. They neither cast
// physical-light shadows nor participate in depth/normal/deferred prepasses.
macro_rules! screen_space_passes {
    () => {
        fn enable_shadows() -> bool {
            false
        }
        fn enable_prepass() -> bool {
            false
        }
    };
}
#[derive(ShaderType, Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub base: LinearRgba,
    pub accent: LinearRgba,
    pub second: LinearRgba,
    pub shadow: LinearRgba,
    // time, dark, reserved, aspect
    pub scene: Vec4,
    // normalized cover center x/y (bottom-up), glow radius, width
    pub cover: Vec4,
    // viewport width/height, cover bottom (top-down), unused
    pub screen: Vec4,
    // glow, reserved, reserved, wave strength
    pub look: Vec4,
    // playback activity, image crossfade, text reveal, unused
    pub motion: Vec4,
}
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct CoverMaterial {
    #[texture(0)]
    #[sampler(1)]
    pub texture: Handle<Image>,
    #[uniform(2)]
    pub params: Vec4,
    #[texture(3)]
    #[sampler(4)]
    pub alternate: Handle<Image>,
}
impl Material for CoverMaterial {
    screen_space_passes!();
    fn fragment_shader() -> ShaderRef {
        player_shader("cover.wesl")
    }
}
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct Environment {
    #[uniform(0)]
    pub frame: Frame,
    #[texture(1)]
    #[sampler(2)]
    pub color_field: Handle<Image>,
}
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct ColorField {
    #[uniform(0)]
    pub frame: Frame,
}
impl Material for ColorField {
    screen_space_passes!();
    fn fragment_shader() -> ShaderRef {
        player_shader("color_field.wesl")
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }
}
impl Material for Environment {
    screen_space_passes!();
    fn fragment_shader() -> ShaderRef {
        player_shader("background.wesl")
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }
}
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct Surface {
    #[uniform(0)]
    pub frame: Frame,
    #[texture(1)]
    #[sampler(2)]
    pub normal: Handle<Image>,
}
impl Material for Surface {
    screen_space_passes!();
    fn fragment_shader() -> ShaderRef {
        player_shader("sea.wesl")
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }
}
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct Reflection {
    #[uniform(0)]
    pub frame: Frame,
    #[texture(1)]
    #[sampler(2)]
    pub cover: Handle<Image>,
    #[texture(3)]
    #[sampler(4)]
    pub normal: Handle<Image>,
    #[texture(5)]
    #[sampler(6)]
    pub words: Handle<Image>,
    #[texture(7)]
    #[sampler(8)]
    pub alternate: Handle<Image>,
}
impl Material for Reflection {
    screen_space_passes!();
    fn fragment_shader() -> ShaderRef {
        player_shader("reflection.wesl")
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }
}
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct Composite {
    #[uniform(0)]
    pub viewport: Vec4,
    #[texture(1)]
    #[sampler(2)]
    pub texture: Handle<Image>,
}
impl Material for Composite {
    screen_space_passes!();
    fn fragment_shader() -> ShaderRef {
        player_shader("sea_composite.wesl")
    }
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct Solid {
    #[uniform(0)]
    pub color: LinearRgba,
}
impl Material for Solid {
    screen_space_passes!();
    fn fragment_shader() -> ShaderRef {
        player_shader("solid.wesl")
    }
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct ContactShadow {
    #[uniform(0)]
    pub color: LinearRgba,
}
impl Material for ContactShadow {
    screen_space_passes!();
    fn fragment_shader() -> ShaderRef {
        player_shader("shadow.wesl")
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }
}
