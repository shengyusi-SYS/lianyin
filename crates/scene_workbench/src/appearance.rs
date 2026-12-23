//! Developer-file loading is a host responsibility, never part of the renderer.
use super::*;
use lianyin_player_scene::Appearance;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    glow_strength: f32,
    wave_strength: f32,
    wave_speed: f32,
    cover_transition_seconds: f32,
    environment_transition_seconds: f32,
    motion_fade_seconds: f32,
}
pub(crate) fn load() -> Result<Appearance> {
    let bytes = fs::read(
        Path::new(ASSETS)
            .with_file_name("workbench-assets")
            .join("design_workbench/appearance.json"),
    )?;
    let f: File = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        [f.glow_strength, f.wave_strength]
            .iter()
            .all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
        "invalid scene appearance strength"
    );
    anyhow::ensure!(
        [
            f.wave_speed,
            f.cover_transition_seconds,
            f.environment_transition_seconds,
            f.motion_fade_seconds
        ]
        .iter()
        .all(|v| v.is_finite() && *v > 0.0),
        "invalid scene appearance timing"
    );
    Ok(Appearance {
        glow_strength: f.glow_strength,
        wave_strength: f.wave_strength,
        wave_speed: f.wave_speed,
        cover_transition_seconds: f.cover_transition_seconds,
        environment_transition_seconds: f.environment_transition_seconds,
        motion_fade_seconds: f.motion_fade_seconds,
    })
}
