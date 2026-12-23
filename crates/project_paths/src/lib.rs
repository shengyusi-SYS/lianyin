//! Runtime source-tree discovery for build tools and desktop development.
//! Never use the checkout path embedded in a reused executable.

use std::path::{Path, PathBuf};

/// Cargo supplies the selected package directory at runtime (including
/// `cargo run --manifest-path`). Direct invocations use the working directory,
/// then the executable's actual location (for development binaries in target/).
/// Installed applications may have neither; their callers keep the normal
/// packaged-assets / application-data fallback.
pub fn workspace_root() -> Option<PathBuf> {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let current_dir = std::env::current_dir().ok();
    let executable = std::env::current_exe().ok();
    resolve_workspace_root(
        manifest_dir.as_deref(),
        current_dir.as_deref(),
        executable.as_deref().and_then(Path::parent),
    )
}

fn resolve_workspace_root(
    manifest_dir: Option<&Path>,
    current_dir: Option<&Path>,
    executable_dir: Option<&Path>,
) -> Option<PathBuf> {
    manifest_dir
        .into_iter()
        .chain(current_dir)
        .chain(executable_dir)
        .flat_map(Path::ancestors)
        .find(|root| {
            root.is_absolute() && root.join("Cargo.toml").is_file() && root.join("crates/lianyin/Cargo.toml").is_file()
        })
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    // T1: synthetic source layouts only; no process environment or cwd mutation.
    fn workspace(parent: &Path, name: &str) -> PathBuf {
        let root = parent.join(name);
        std::fs::create_dir_all(root.join("crates/lianyin")).unwrap();
        for manifest in ["Cargo.toml", "crates/lianyin/Cargo.toml"] {
            std::fs::write(root.join(manifest), "").unwrap();
        }
        root
    }

    #[test]
    fn runtime_manifest_selects_the_invoked_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let selected = workspace(temp.path(), "selected");
        let other = workspace(temp.path(), "other");
        for member in ["tools/android-signer", "crates/lianyin", "crates/frontend"] {
            assert_eq!(
                resolve_workspace_root(
                    Some(&selected.join(member)),
                    Some(&other),
                    Some(&other.join("target/debug"))
                ),
                Some(selected.clone())
            );
        }
    }

    #[test]
    fn direct_invocation_uses_the_current_workspace_not_a_binary_location() {
        let temp = tempfile::tempdir().unwrap();
        let selected = workspace(temp.path(), "selected");
        let other = workspace(temp.path(), "binary-origin");
        let unrelated = temp.path().join("unrelated");
        for manifest in [None, Some(unrelated.as_path())] {
            assert_eq!(
                resolve_workspace_root(
                    manifest,
                    Some(&selected.join("crates/lianyin")),
                    Some(&other.join("target/debug"))
                ),
                Some(selected.clone())
            );
        }
        assert_eq!(
            resolve_workspace_root(None, Some(&unrelated), Some(&selected.join("target/debug"))),
            Some(selected)
        );
    }

    #[test]
    fn outside_a_lianyin_checkout_has_no_source_tree_fallback() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("Cargo.toml"), "[workspace]").unwrap();
        assert_eq!(
            resolve_workspace_root(None, Some(temp.path()), Some(&temp.path().join("installed"))),
            None
        );
        assert_eq!(resolve_workspace_root(None, None, None), None);
    }
}
