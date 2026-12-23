use std::{io, path::PathBuf, sync::OnceLock};

use directories::ProjectDirs;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

#[derive(Debug, thiserror::Error)]
pub enum DataDirectoryError {
    #[error("select the data directory before initializing logging or storage")]
    AlreadyInitialized,
    #[error("failed to prepare the selected data directory: {0}")]
    Prepare(#[from] io::Error),
}

/// Select this process's profile before any path, logging or storage access.
pub fn initialize_data_dir(path: Option<PathBuf>) -> Result<(), DataDirectoryError> {
    initialize(&DATA_DIR, path)
}

pub(super) fn data_dir() -> PathBuf {
    DATA_DIR.get_or_init(default_data_dir).clone()
}

fn default_data_dir() -> PathBuf {
    ProjectDirs::from("fun.eztools", "EZtools", "lianyin")
        .expect("Failed to get project directories")
        .data_dir()
        .to_path_buf()
}

/// Resolve a profile path for local preferences without creating it or selecting
/// the process-wide storage instance (for example, when rendering CLI help).
pub fn resolve_data_dir(path: Option<PathBuf>) -> PathBuf {
    path.unwrap_or_else(default_data_dir)
}

fn initialize(selected: &OnceLock<PathBuf>, path: Option<PathBuf>) -> Result<(), DataDirectoryError> {
    if selected.get().is_some() {
        return Err(DataDirectoryError::AlreadyInitialized);
    }
    let path = resolve_data_dir(path);
    std::fs::create_dir_all(&path)?;
    let canonical = dunce::canonicalize(path)?;
    selected
        .set(canonical)
        .map_err(|_| DataDirectoryError::AlreadyInitialized)
}

#[cfg(test)]
mod tests {
    use super::*;

    // T1: the real profile-selection boundary with an isolated process cell
    // and directory, without changing environment or the application's global.
    #[test]
    fn cli_release_data_dir_selects_and_prepares_only_the_requested_profile() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("profile");
        let expected = dunce::canonicalize(root.path()).unwrap().join("profile");
        let selected = OnceLock::new();

        initialize(&selected, Some(path.clone())).unwrap();

        assert_eq!(selected.get(), Some(&expected));
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
    }

    #[test]
    fn cli_release_data_dir_preserves_existing_files_and_rejects_runtime_reselection() {
        let root = tempfile::tempdir().unwrap();
        let existing = root.path().join("profile");
        std::fs::create_dir(&existing).unwrap();
        std::fs::write(existing.join("retained"), b"existing-profile-content").unwrap();
        let selected = OnceLock::new();
        initialize(&selected, Some(existing.clone())).unwrap();
        let another = root.path().join("another");

        assert!(matches!(
            initialize(&selected, Some(another.clone())),
            Err(DataDirectoryError::AlreadyInitialized)
        ));
        assert_eq!(selected.get(), Some(&dunce::canonicalize(&existing).unwrap()));
        assert_eq!(
            std::fs::read(existing.join("retained")).unwrap(),
            b"existing-profile-content"
        );
        assert!(!another.exists());
    }
}
