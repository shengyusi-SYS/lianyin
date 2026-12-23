//! Validated immutable cover bytes and the narrow publication/retention boundary.
use image::DynamicImage;
use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

static FILES: Mutex<()> = Mutex::new(());

pub struct CoverFiles {
    _guard: MutexGuard<'static, ()>,
    root: PathBuf,
}

pub fn cover_files() -> io::Result<CoverFiles> {
    Ok(CoverFiles {
        _guard: FILES
            .lock()
            .map_err(|_| io::Error::other("cover publication lock poisoned"))?,
        root: crate::covers_dir(),
    })
}

fn decode(hash: &str, bytes: &[u8]) -> io::Result<DynamicImage> {
    if !crate::is_valid_cover_hash(hash) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid cover hash"));
    }
    // Existing references include historical directory locator keys. Validate
    // bytes here; producers own content digests and source-specific identity checks.
    image::load_from_memory_with_format(bytes, image::ImageFormat::WebP)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid WebP cover"))
}

fn validate(hash: &str, bytes: &[u8]) -> io::Result<()> {
    decode(hash, bytes).map(|_| ())
}

impl CoverFiles {
    fn path(&self, hash: &str) -> io::Result<PathBuf> {
        if !crate::is_valid_cover_hash(hash) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid cover hash"));
        }
        Ok(self.root.join(&hash[..hash.len().min(3)]).join(format!("{hash}.webp")))
    }

    /// Inventory checks only observe the file; acquisition/publication validates bytes.
    pub fn exists(&self, hash: &str) -> bool {
        self.path(hash).is_ok_and(|path| path.is_file())
    }

    pub fn load(&self, hash: &str) -> Option<Vec<u8>> {
        let bytes = fs::read(self.path(hash).ok()?).ok()?;
        validate(hash, &bytes).ok()?;
        Some(bytes)
    }

    /// Return the validated pixels so image consumers do not decode the file twice.
    pub fn load_decoded(&self, hash: &str) -> Option<DynamicImage> {
        let bytes = fs::read(self.path(hash).ok()?).ok()?;
        decode(hash, &bytes).ok()
    }

    /// Complete bytes replace a corrupt entry atomically; validation failure leaves it untouched.
    pub fn publish(&self, hash: &str, bytes: &[u8]) -> io::Result<()> {
        let path = self.path(hash)?;
        validate(hash, bytes)?;
        if self.load(hash).is_some() {
            return Ok(());
        }
        let dir = path.parent().ok_or_else(|| io::Error::other("cover parent missing"))?;
        fs::create_dir_all(dir)?;
        let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
        temporary.write_all(bytes)?;
        temporary.flush()?;
        temporary.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    /// Callers query protected references while holding this same guard.
    pub fn clear_unreferenced(&self, protected: &HashSet<String>) -> io::Result<u64> {
        fn visit(dir: &Path, protected: &HashSet<String>) -> io::Result<u64> {
            if !dir.exists() {
                return Ok(0);
            }
            let mut removed = 0;
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    removed += visit(&entry.path(), protected)?;
                } else if kind.is_file() && entry.path().extension().is_some_and(|e| e == "webp") {
                    let hash = entry
                        .path()
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if !protected.contains(&hash) {
                        fs::remove_file(entry.path())?;
                        removed += 1;
                    }
                }
            }
            Ok(removed)
        }
        visit(&self.root, protected)
    }
}

pub fn save_cover_to_disk(hash: &str, bytes: &[u8]) -> io::Result<()> {
    cover_files()?.publish(hash, bytes)
}
pub fn load_cover_from_disk(hash: &str) -> Option<Vec<u8>> {
    cover_files().ok()?.load(hash)
}

/// Read and fully validate a cover, retaining the decoded image for its consumer.
pub fn load_decoded_cover_from_disk(hash: &str) -> Option<DynamicImage> {
    cover_files().ok()?.load_decoded(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e10_auxiliary_publication_repairs_damage_and_preserves_legacy_references() {
        let root = tempfile::tempdir().unwrap();
        let files = CoverFiles {
            _guard: FILES.lock().unwrap(),
            root: root.path().to_path_buf(),
        };
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 3)
            .write_to(&mut bytes, image::ImageFormat::WebP)
            .unwrap();
        let bytes = bytes.into_inner();
        let legacy = "0123456789abcdef0123456789abcdef";
        files.publish(legacy, &bytes).unwrap();
        assert_eq!(files.load(legacy).unwrap(), bytes);
        let decoded = files.load_decoded(legacy).unwrap().into_rgba8();
        assert_eq!(decoded.dimensions(), (2, 3));
        assert!(decoded.pixels().all(|pixel| pixel.0 == [0, 0, 0, 255]));
        assert!(files.publish(legacy, b"truncated").is_err());
        assert_eq!(files.load(legacy).unwrap(), bytes);
        fs::write(files.path(legacy).unwrap(), b"broken").unwrap();
        assert!(files.load(legacy).is_none());
        assert!(files.load_decoded(legacy).is_none());
        files.publish(legacy, &bytes).unwrap();
        files.publish("unreferenced", &bytes).unwrap();
        assert_eq!(
            files.clear_unreferenced(&HashSet::from([legacy.to_owned()])).unwrap(),
            1
        );
        assert_eq!(files.load(legacy).unwrap(), bytes);
        assert_eq!(files.load_decoded(legacy).unwrap().into_rgba8(), decoded);
        assert!(files.load("unreferenced").is_none());
        assert!(files.load_decoded("unreferenced").is_none());
        assert!(files.load_decoded("../invalid").is_none());
    }
}
