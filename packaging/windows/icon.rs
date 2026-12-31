//! Embed resources only in the requested executable, even in a package with a library.
use std::env;

pub fn embed(binary: &str, description: &str) {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    const ICON: &str = "../../packaging/windows/lianyin.ico";
    println!("cargo:rerun-if-changed={ICON}");
    winresource::WindowsResource::new()
        .set_icon(ICON)
        .set("ProductName", "涟音")
        .set("FileDescription", description)
        .compile_for(binary)
        .expect("failed to embed the Lianyin Windows executable icon");
}
