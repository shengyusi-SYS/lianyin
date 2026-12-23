use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use tracing::warn;

use crate::metadata::convert_cover_to_webp;

const CANDIDATE_NAMES: &[&str] = &["folder", "cover", "front", "album", "poster"];
const CANDIDATE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryCoverAsset {
    pub cover_hash: String,
    pub webp_bytes: Vec<u8>,
}

pub fn discover_directory_cover(dir: &Path, _endpoint_id: &str) -> Result<Option<DirectoryCoverAsset>> {
    if !dir.is_dir() {
        return Ok(None);
    }

    discover_directory_cover_from_paths(collect_candidate_paths(dir)?)
}

/// Consume regular-file candidates already observed by a directory enumeration.
/// Candidate ordering and fallback are identical to the standalone discovery API.
pub fn discover_directory_cover_from_paths(paths: Vec<PathBuf>) -> Result<Option<DirectoryCoverAsset>> {
    let candidates = order_candidate_paths(paths);
    if candidates.is_empty() {
        return Ok(None);
    }
    let mut last_error = anyhow::anyhow!("directory cover candidates unavailable");
    for candidate_path in candidates {
        let data = match fs::read(&candidate_path) {
            Ok(data) => data,
            Err(error) => {
                warn!(path = %candidate_path.display(), error = %error, "读取目录封面候选失败");
                last_error = error.into();
                continue;
            }
        };

        let webp_bytes = match convert_cover_to_webp(&data) {
            Ok(webp_bytes) => webp_bytes,
            Err(error) => {
                warn!(path = %candidate_path.display(), error = %error, "目录封面候选转码失败，继续尝试下一个候选");
                last_error = error;
                continue;
            }
        };

        let cover_hash = format!("{:X}", md5::compute(&webp_bytes));

        return Ok(Some(DirectoryCoverAsset { cover_hash, webp_bytes }));
    }

    Err(last_error)
}

fn collect_candidate_paths(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file())
        .collect();
    Ok(entries)
}

/// A name-only filter; the caller supplies the observed regular-file type.
pub fn is_directory_cover_candidate(path: &Path) -> bool {
    CANDIDATE_NAMES.iter().any(|name| {
        CANDIDATE_EXTENSIONS
            .iter()
            .any(|extension| match_candidate(path, name, extension))
    })
}

fn order_candidate_paths(mut entries: Vec<PathBuf>) -> Vec<PathBuf> {
    entries.sort();

    let mut candidates = Vec::new();
    for name in CANDIDATE_NAMES {
        for extension in CANDIDATE_EXTENSIONS {
            if let Some(path) = entries
                .iter()
                .find(|path| match_candidate(path, name, extension))
                .cloned()
            {
                candidates.push(path);
            }
        }
    }

    candidates
}

fn match_candidate(path: &Path, name: &str, extension: &str) -> bool {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| stem.to_ascii_lowercase());
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());

    stem.as_deref() == Some(name) && ext.as_deref() == Some(extension)
}

#[cfg(test)]
pub(crate) fn assert_directory_cover_selects_first_valid_candidate() {
    let temp_dir = std::env::temp_dir().join(format!("lianyin-dir-cover-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&temp_dir).unwrap();

    fs::write(temp_dir.join("folder.jpg"), b"not-an-image").unwrap();
    write_test_image(&temp_dir.join("folder.png"), image::ImageFormat::Png, 8, 8).unwrap();
    write_test_image(&temp_dir.join("cover.jpg"), image::ImageFormat::Jpeg, 4, 4).unwrap();

    let asset = discover_directory_cover(&temp_dir, "endpoint-a").unwrap().unwrap();
    let selected_path = temp_dir.join("folder.png");
    let selected_bytes = convert_cover_to_webp(&fs::read(&selected_path).unwrap()).unwrap();
    let expected_hash = format!("{:X}", md5::compute(&selected_bytes));

    assert_eq!(asset.cover_hash, expected_hash);
    assert!(!asset.webp_bytes.is_empty());

    fs::remove_dir_all(&temp_dir).ok();
}

#[cfg(test)]
pub(crate) fn assert_directory_cover_hash_changes_when_candidate_metadata_changes() {
    let temp_dir = std::env::temp_dir().join(format!("lianyin-dir-cover-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&temp_dir).unwrap();

    let candidate_path = temp_dir.join("folder.png");
    write_test_image(&candidate_path, image::ImageFormat::Png, 4, 4).unwrap();
    let first = discover_directory_cover(&temp_dir, "endpoint-a").unwrap().unwrap();

    write_test_image(&candidate_path, image::ImageFormat::Png, 16, 16).unwrap();
    let second = discover_directory_cover(&temp_dir, "endpoint-a").unwrap().unwrap();

    assert_ne!(first.cover_hash, second.cover_hash);

    fs::remove_dir_all(&temp_dir).ok();
}

#[cfg(test)]
fn write_test_image(path: &Path, format: image::ImageFormat, width: u32, height: u32) -> Result<()> {
    let image = image::DynamicImage::ImageRgba8(image::ImageBuffer::from_fn(width, height, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 180, 255])
    }));
    let mut cursor = std::io::Cursor::new(Vec::new());
    image.write_to(&mut cursor, format)?;
    fs::write(path, cursor.into_inner())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_first_valid_candidate() {
        assert_directory_cover_selects_first_valid_candidate();
    }

    #[test]
    fn hash_changes_when_candidate_metadata_changes() {
        assert_directory_cover_hash_changes_when_candidate_metadata_changes();
    }
}
