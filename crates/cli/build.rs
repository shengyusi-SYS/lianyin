#[path = "../../packaging/windows/icon.rs"]
mod windows_icon;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    windows_icon::embed("lianyinctl", "涟音命令行控制器");
}
