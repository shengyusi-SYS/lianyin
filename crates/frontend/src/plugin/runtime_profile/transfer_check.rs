//! Explicit real-GPU check, separate from throughput measurements.

use std::time::{Duration, Instant};

use bevy::{
    asset::RenderAssetUsages,
    prelude::*,
    render::{
        gpu_readback::{ReadbackComplete, ReadbackOnce},
        render_resource::BufferUsages,
        storage::ShaderBuffer,
        view::screenshot::{Screenshot, ScreenshotCaptured},
    },
};

const WORDS: [u32; 4] = [0x0102_0304, 0x1357_9bdf, 0x55aa_00ff, 0xfedc_ba98];

#[derive(Resource)]
struct TransferCheck {
    started: Instant,
    requested: bool,
}

pub(super) fn install(app: &mut App) {
    app.insert_resource(TransferCheck {
        started: Instant::now(),
        requested: false,
    })
    .add_systems(Update, request);
}

fn request(mut commands: Commands, mut buffers: ResMut<Assets<ShaderBuffer>>, mut check: ResMut<TransferCheck>) {
    if check.requested || check.started.elapsed() < Duration::from_secs(3) {
        return;
    }
    check.requested = true;
    let mut buffer = ShaderBuffer::new(WORDS.to_vec(), RenderAssetUsages::default());
    // No compute shader is needed; exercise upload, copy and asynchronous map.
    buffer.buffer_usage = BufferUsages::COPY_SRC | BufferUsages::COPY_DST;
    commands
        .spawn(ReadbackOnce::buffer(buffers.add(buffer)))
        .observe(check_buffer);
    commands.spawn(Screenshot::primary_window()).observe(check_screenshot);
    info!("PERF_TRANSFER_CHECK requested real screenshot and buffer readback");
}

fn check_buffer(event: On<ReadbackComplete>) {
    let words: Vec<_> = event
        .data
        .chunks_exact(4)
        .map(|chunk| u32::from_ne_bytes(chunk.try_into().expect("four-byte chunk")))
        .collect();
    let passed = event.data.len() == WORDS.len() * 4 && words == WORDS;
    info!(passed, bytes = event.data.len(), "PERF_TRANSFER_CHECK buffer complete");
    assert!(passed, "GPU readback must preserve the uploaded words");
}

fn check_screenshot(event: On<ScreenshotCaptured>) {
    let image = &event.image;
    let bytes = image.data.as_deref().unwrap_or_default();
    let mut pixels = bytes.chunks_exact(4);
    let nonuniform = pixels.next().is_some_and(|first| pixels.any(|pixel| pixel != first));
    let passed = image.width() > 0 && image.height() > 0 && nonuniform;
    info!(
        passed,
        width = image.width(),
        height = image.height(),
        bytes = bytes.len(),
        "PERF_TRANSFER_CHECK screenshot complete"
    );
    assert!(passed, "GPU screenshot must contain the rendered window");
}
