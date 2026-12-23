//! Durable, version-scoped progress. Only a flushed extent is reusable after reopening.
//! This index contains no authorization, display identity or publication decision.

use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

use lianyin_share::structs::resource::ResourceFileVersion;

use rangemap::RangeSet;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

#[derive(Serialize, Deserialize)]
struct Progress {
    length: u64,
    written: Vec<std::ops::Range<u64>>,
}

fn progress(part: &Path) -> Option<Progress> {
    let index = File::open(part.with_extension("ranges")).ok()?;
    let progress: Progress = serde_json::from_reader(index).ok()?;
    let size = part.metadata().ok()?.len().min(progress.length);
    let mut previous = 0;
    for range in &progress.written {
        if range.is_empty() || range.start < previous || range.end > size {
            return None;
        }
        previous = range.end;
    }
    (previous > 0).then_some(progress)
}

pub(crate) fn versioned_path(cache: &Path, key: blake3::Hash) -> PathBuf {
    cache.join(".tmp").join(format!("resource-{key}.part"))
}

pub(crate) fn recorded_bytes(part: &Path, version: ResourceFileVersion) -> u64 {
    // Only version-keyed parts have sparse resumable extents. Temporary
    // sequential streams and decoder scratch files have no range index.
    let versioned = part
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix("resource-"))
        .is_some_and(|s| blake3::Hash::from_hex(s).is_ok());
    if !versioned {
        return version.size;
    }
    if let Some(record) = progress(part) {
        return record.written.iter().map(|range| range.end - range.start).sum();
    }
    // An interrupted first tail write also has no index. Never infer that
    // its unfilled prefix was received from the apparent file length.
    if let Some(cache) = part.parent().and_then(Path::parent)
        && let Ok(pending) = super::publication::pending_parts(cache)
        && pending
            .iter()
            .any(|(path, observed)| path == part && observed == &version)
    {
        return version.size;
    }
    0
}

pub(crate) fn forget(part: &Path) {
    let _ = std::fs::remove_file(part.with_extension("ranges"));
}

pub(super) fn restore(file: &NamedTempFile, length: u64) -> io::Result<RangeSet<u64>> {
    if let Some(record) = progress(file.path()).filter(|record| record.length == length) {
        return Ok(record.written.into_iter().collect());
    }
    // A receipt can own a complete .part after the range index was retired.
    // Never truncate that file or infer coverage from its apparent length.
    if file.as_file().metadata()?.len() != 0 {
        return Err(io::Error::other("audio part has no matching progress"));
    }
    Ok(RangeSet::new())
}

pub(super) fn checkpoint(file: &mut NamedTempFile, length: u64, written: &RangeSet<u64>) -> io::Result<()> {
    file.as_file().sync_data()?;
    let mut index = NamedTempFile::new_in(file.path().parent().unwrap())?;
    serde_json::to_writer(
        &mut index,
        &Progress {
            length,
            written: written.iter().cloned().collect(),
        },
    )?;
    index.as_file().sync_all()?;
    index.persist(file.path().with_extension("ranges"))?;
    file.disable_cleanup(true);
    Ok(())
}
