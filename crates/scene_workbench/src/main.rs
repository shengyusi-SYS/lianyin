fn main() -> anyhow::Result<()> {
    if std::env::args().any(|a| a == "--composition") {
        lianyin_scene_workbench::run()
    } else {
        lianyin_scene_workbench::run_scene()
    }
}
