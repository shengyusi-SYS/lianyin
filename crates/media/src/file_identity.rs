//! Complete-file identity only; metadata adoption and resource binding live in AppDb.

use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    path::Path,
    time::UNIX_EPOCH,
};

use lianyin_share::structs::resource::{FileContentKey, FileContentKeyError, ResourceFileVersion};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum FileIdentityError {
    #[error("file identity calculation was cancelled")]
    Cancelled,
    #[error("could not read the resource observation")]
    Io(#[from] io::Error),
    #[error("file modification time is outside the supported observation range")]
    ObservationTimeOutOfRange,
    #[error("could not construct the complete file key")]
    ContentKey(#[from] FileContentKeyError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileIdentityCheck {
    Verified {
        content_key: FileContentKey,
        file_version: ResourceFileVersion,
    },
    Changed,
}

pub fn resource_file_version(metadata: &Metadata) -> Result<ResourceFileVersion, FileIdentityError> {
    let modified = metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| FileIdentityError::ObservationTimeOutOfRange)?;
    Ok(ResourceFileVersion {
        size: metadata.len(),
        modified_ns: Some(
            u64::try_from(modified.as_nanos()).map_err(|_| FileIdentityError::ObservationTimeOutOfRange)?,
        ),
    })
}

/// The caller runs blocking I/O within its bounded worker and validates the DB observation on commit.
pub fn hash_file_for_observation(
    path: &Path,
    expected: ResourceFileVersion,
) -> Result<FileIdentityCheck, FileIdentityError> {
    hash_file_for_observation_with_cancel(path, expected, || false)
}

/// Cooperative cancellation is checked between bounded reads, not within a blocked OS read.
pub fn hash_file_for_observation_with_cancel(
    path: &Path,
    expected: ResourceFileVersion,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<FileIdentityCheck, FileIdentityError> {
    if is_cancelled() {
        return Err(FileIdentityError::Cancelled);
    }
    let mut file = File::open(path)?;
    let before = resource_file_version(&file.metadata()?)?;
    if before != expected {
        return Ok(FileIdentityCheck::Changed);
    }
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if is_cancelled() {
            return Err(FileIdentityError::Cancelled);
        }
        let count = match file.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .ok_or_else(|| io::Error::other("file length exceeds u64"))?;
        if total > before.size {
            return Ok(FileIdentityCheck::Changed);
        }
        hasher.update(&buffer[..count]);
    }
    let after = resource_file_version(&file.metadata()?)?;
    let at_path = resource_file_version(&fs::metadata(path)?)?;
    if before != after || before != at_path || total != before.size {
        return Ok(FileIdentityCheck::Changed);
    }
    if is_cancelled() {
        return Err(FileIdentityError::Cancelled);
    }
    let content_key = FileContentKey::from_blake3_hex(hasher.finalize().to_hex().as_str())?;
    Ok(FileIdentityCheck::Verified {
        content_key,
        file_version: before,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn file_identity_cooperative_cancellation_never_returns_a_complete_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cancel.bin");
        fs::write(&path, vec![7u8; 3 * 64 * 1024]).unwrap();
        let version = resource_file_version(&fs::metadata(&path).unwrap()).unwrap();
        let mut checks = 0;
        let result = hash_file_for_observation_with_cancel(&path, version, || {
            checks += 1;
            checks >= 3
        });
        assert!(matches!(result, Err(FileIdentityError::Cancelled)));
    }

    #[test]
    fn file_identity_matches_official_vectors_across_complete_reads() {
        // BLAKE3-team/BLAKE3 test_vectors/test_vectors.json: unkeyed default 32-byte output.
        // The reference data repeats bytes 0..=250, independent of the helper under test.
        let dir = tempfile::tempdir().unwrap();
        for (length, digest) in [
            (0, "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"),
            (
                102_400,
                "bc3e3d41a1146b069abffad3c0d44860cf664390afce4d9661f7902e7943e085",
            ),
        ] {
            let path = dir.path().join(format!("{length}.bin"));
            let data: Vec<u8> = (0..=250).cycle().take(length).collect();
            fs::write(&path, data).unwrap();
            let version = resource_file_version(&fs::metadata(&path).unwrap()).unwrap();
            let actual = hash_file_for_observation(&path, version).unwrap();
            assert_eq!(
                actual,
                FileIdentityCheck::Verified {
                    content_key: FileContentKey::from_blake3_hex(digest).unwrap(),
                    file_version: version,
                }
            );
        }
    }

    #[test]
    fn file_identity_changed_observation_never_returns_an_installable_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("changed.bin");
        fs::write(&path, b"original").unwrap();
        let observed = resource_file_version(&fs::metadata(&path).unwrap()).unwrap();
        fs::write(&path, b"different bytes").unwrap();
        assert_eq!(
            hash_file_for_observation(&path, observed).unwrap(),
            FileIdentityCheck::Changed
        );
    }

    #[test]
    fn file_identity_missing_file_preserves_io_error_kind() {
        let dir = tempfile::tempdir().unwrap();
        let result = hash_file_for_observation(
            &dir.path().join("missing.bin"),
            ResourceFileVersion {
                size: 0,
                modified_ns: None,
            },
        );
        assert!(matches!(result, Err(FileIdentityError::Io(error)) if error.kind() == io::ErrorKind::NotFound));
    }
}
