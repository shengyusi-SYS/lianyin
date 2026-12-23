use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    embed_build_revision();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "windows" && matches!(target_env.as_str(), "msvc" | "gnu") {
        embed_windows_icon_resource(&target_env);
    } else if target_os == "android" {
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

fn embed_windows_icon_resource(target_env: &str) {
    let icon_path = "../../packaging/windows/lianyin.ico";
    println!("cargo:rerun-if-changed={icon_path}");
    let mut res = winres::WindowsResource::new();
    res.set_icon(icon_path);
    res.set("ProductName", "涟音");
    res.set("FileDescription", "涟音");
    res.compile().expect("failed to embed Windows icon resource");

    let resource_artifact_name = match target_env {
        "msvc" => "resource.lib",
        "gnu" => "resource.o",
        _ => return,
    };
    let resource_artifact =
        PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR must be set by Cargo")).join(resource_artifact_name);
    println!("cargo:rustc-link-arg-bin=lianyin={}", resource_artifact.display());
}
