//! A completed file is the import boundary; a failed sibling does not undo it.
use std::{
    ffi::OsString,
    fs::File,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

#[derive(Default, Debug)]
pub(crate) struct ImportOutcome {
    pub copied: Vec<PathBuf>,
    pub failed: usize,
}

pub(super) fn copy_selected<T>(
    items: impl IntoIterator<Item = T>,
    directory: &Path,
    mut copy: impl FnMut(T, &Path) -> Result<PathBuf>,
) -> ImportOutcome {
    let mut outcome = ImportOutcome::default();
    for item in items {
        match copy(item, directory) {
            Ok(path) => outcome.copied.push(path),
            Err(_) => outcome.failed += 1,
        }
    }
    outcome
}

#[derive(Clone, Copy)]
pub(super) enum Destination {
    Library,
    OpenedDocument,
}

pub(super) fn copy_file(source: &Path, name: &Path, directory: &Path, mode: Destination) -> Result<PathBuf> {
    let filename = name.file_name().context("Selected file has no filename")?;
    let mut input = File::open(source)?;
    anyhow::ensure!(input.metadata()?.is_file(), "Selected item is not a file");
    std::fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    let copied = std::io::copy(&mut input, temporary.as_file_mut())?;
    if let Destination::OpenedDocument = mode {
        anyhow::ensure!(copied > 0, "Empty audio document");
        let destination = directory.join(filename);
        temporary.persist(&destination)?;
        return Ok(destination);
    }
    temporary.as_file().sync_all()?;
    for suffix in 0u32.. {
        let filename = if suffix == 0 {
            filename.to_os_string()
        } else {
            let mut unique = OsString::from(name.file_stem().context("Selected file has no stem")?);
            unique.push(format!(" ({})", suffix + 1));
            if let Some(extension) = name.extension() {
                unique.push(".");
                unique.push(extension);
            }
            unique
        };
        let destination = directory.join(filename);
        match temporary.persist_noclobber(&destination) {
            Ok(_) => return Ok(destination),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => temporary = error.file,
            Err(error) => return Err(error.error.into()),
        }
    }
    anyhow::bail!("No available import filename")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real temporary files exercise commit/retention. UIKit selection and
    // security-scoped coordination remain device acceptance, not mock claims.
    #[test]
    fn ios_file_import_keeps_duplicates_partial_success_and_reopens_committed_bytes() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("tone.wav");
        std::fs::write(&source, b"selected audio").unwrap();
        let destination = root.path().join("Music");
        let missing = root.path().join("missing.wav");
        let outcome = copy_selected([&source, &missing, &source], &destination, |path, directory| {
            copy_file(path, path, directory, Destination::Library)
        });
        assert_eq!(outcome.copied.len(), 2);
        assert_eq!(outcome.failed, 1);
        assert_ne!(outcome.copied[0], outcome.copied[1]);
        assert_eq!(outcome.copied[0].file_name().unwrap(), "tone.wav");
        for path in &outcome.copied {
            assert_eq!(std::fs::read(path).unwrap(), b"selected audio");
            assert_eq!(path.extension().unwrap(), "wav");
        }
        assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 2);
        assert_eq!(std::fs::read(source).unwrap(), b"selected audio");
    }

    #[test]
    fn ios_file_import_opening_a_document_refreshes_one_copy() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a song.wav");
        let cache = root.path().join("Caches");
        let copy = || copy_file(&source, &source, &cache, Destination::OpenedDocument).unwrap();
        std::fs::write(&source, b"first").unwrap();
        let opened = copy();
        std::fs::write(&source, b"second").unwrap();
        assert_eq!(copy(), opened);
        assert_eq!(std::fs::read(opened).unwrap(), b"second");
    }

    #[test]
    fn ios_file_import_cancel_and_failed_selection_leave_no_published_file() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("Music");
        let cancelled = copy_selected(std::iter::empty::<&Path>(), &destination, |path, directory| {
            copy_file(path, path, directory, Destination::Library)
        });
        assert!(cancelled.copied.is_empty());
        assert_eq!(cancelled.failed, 0);
        assert!(!destination.exists());
        let missing = root.path().join("missing.wav");
        let failed = copy_selected([missing.as_path()], &destination, |path, directory| {
            copy_file(path, path, directory, Destination::Library)
        });
        assert!(failed.copied.is_empty());
        assert_eq!(failed.failed, 1);
        assert!(!destination.exists() || std::fs::read_dir(destination).unwrap().next().is_none());
    }
}
