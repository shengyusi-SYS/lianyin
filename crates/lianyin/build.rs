use std::{env, path::Path, process::Command};

#[path = "../../packaging/windows/icon.rs"]
mod windows_icon;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    embed_build_revision();
    windows_icon::embed("lianyin", "涟音");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        // Packed relocations are supported by the app's minimum Android API (26).
        println!("cargo:rustc-link-arg-cdylib=-Wl,--pack-dyn-relocs=android");
    }
}

fn embed_build_revision() {
    let manifest = env::var("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let root = Path::new(&manifest).join("../..");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("--no-optional-locks")
            .current_dir(&root)
            .args(args)
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };

    // Git revisions describe host artifacts. Keep them out of the shared backend cache.
    let branch = git(&["symbolic-ref", "-q", "HEAD"]);
    for name in ["HEAD", "logs/HEAD", "packed-refs"]
        .into_iter()
        .chain(branch.as_deref())
    {
        if let Some(path) = git(&["rev-parse", "--git-path", name]).map(|path| root.join(path))
            && path.exists()
        {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    let revision = git(&["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=LIANYIN_BUILD_REVISION={revision}");
}
