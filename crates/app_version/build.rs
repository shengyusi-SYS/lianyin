use std::{env, fs, path::Path};

fn main() {
    let manifest = env::var("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let root = Path::new(&manifest).join("../..");
    let product_manifest = root.join("crates/lianyin/Cargo.toml");
    println!("cargo:rerun-if-changed={}", product_manifest.display());
    let product: toml::Value = fs::read_to_string(&product_manifest)
        .expect("read release-owner product manifest")
        .parse()
        .expect("parse release-owner product manifest");
    let version = product["package"]["version"]
        .as_str()
        .expect("product manifest package.version must be a string");
    println!("cargo:rustc-env=LIANYIN_APP_VERSION={version}");
}
