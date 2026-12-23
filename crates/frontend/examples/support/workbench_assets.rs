use bevy::{asset::io::AssetSourceBuilder, prelude::*};

/// Preview styles can import the shared styles beside their own source directory.
pub fn register(app: &mut App, frontend: &str) {
    app.register_asset_source("preview", AssetSourceBuilder::platform_default(frontend, None));
}
