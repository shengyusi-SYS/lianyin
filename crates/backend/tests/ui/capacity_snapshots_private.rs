use lianyin_backend::music_player::sendspin_adapter::capacity::{CapacityEvidenceDto, CapacityLayerSnapshot};

fn unavailable<T>() -> T {
    panic!("fixture never runs")
}

fn main() {
    let layer = CapacityLayerSnapshot {
        hard_bytes: 1,
        hard_objects: 1,
        current_bytes: 0,
        current_objects: 0,
        high_water_bytes: 0,
        high_water_objects: 0,
    };
    let _evidence = CapacityEvidenceDto {
        transport: layer,
        body: layer,
        scratch: layer,
        renderer: unavailable(),
    };
}
