use std::{env, path::Path};

#[path = "../../packaging/windows/icon.rs"]
mod windows_icon;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    windows_icon::embed("lianyin-backend", "涟音后台服务");
    let manifest = env::var("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let root = Path::new(&manifest).join("../..");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let plist = root.join("packaging/macos/HeadlessInfo.plist");
        println!("cargo:rerun-if-changed={}", plist.display());
        println!(
            "cargo:rustc-link-arg-bin=lianyin-backend=-Wl,-sectcreate,__TEXT,__info_plist,{}",
            plist.display()
        );
    }
}
