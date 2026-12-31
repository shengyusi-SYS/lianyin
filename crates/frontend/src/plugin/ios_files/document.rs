//! Read provider-owned documents only inside their coordinated access scope.
use std::{
    cell::RefCell,
    ffi::CStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use block2::RcBlock;
use objc2::AnyThread;
use objc2_foundation::{NSFileCoordinator, NSFileCoordinatorReadingOptions, NSURL};

use super::copy::{Destination, copy_file};

struct ScopedAccess<'a> {
    url: &'a NSURL,
    accessed: bool,
}
impl Drop for ScopedAccess<'_> {
    fn drop(&mut self) {
        if self.accessed {
            unsafe {
                self.url.stopAccessingSecurityScopedResource();
            }
        }
    }
}
fn url_path(url: &NSURL) -> PathBuf {
    // NSURL remains alive while its file-system representation is copied.
    let bytes = unsafe { CStr::from_ptr(url.fileSystemRepresentation().as_ptr()) }.to_bytes();
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}
pub(crate) fn open_document(url: &NSURL) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let path = url_path(url);
    if let Ok(local) = std::fs::canonicalize(&path)
        && local.starts_with(lianyin_share::ios_media_dir()?)
    {
        return Ok(local);
    }
    // Only the provider grants access to the original URL. Keep repeat opens
    // at a stable location without importing them into Documents/Music.
    let key = Sha256::digest(path.as_os_str().as_encoded_bytes());
    let directory = PathBuf::from(objc2_foundation::NSHomeDirectory().to_string())
        .join("Library/Caches/opened-audio")
        .join(format!("{key:x}"));
    coordinated_copy(url, &directory, Destination::OpenedDocument)
}

pub(super) fn coordinated_copy(url: &NSURL, directory: &Path, mode: Destination) -> Result<PathBuf> {
    let _access = ScopedAccess {
        url,
        accessed: unsafe { url.startAccessingSecurityScopedResource() },
    };
    let coordinator = NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None);
    let name = url_path(url);
    let result = RefCell::new(None);
    let block = RcBlock::new(|actual: std::ptr::NonNull<NSURL>| {
        // NSFileCoordinator grants access during this synchronous accessor.
        *result.borrow_mut() = Some(copy_file(&url_path(unsafe { actual.as_ref() }), &name, directory, mode));
    });
    let mut error = None;
    coordinator.coordinateReadingItemAtURL_options_error_byAccessor(
        url,
        NSFileCoordinatorReadingOptions::WithoutChanges,
        Some(&mut error),
        &block,
    );
    drop(block);
    anyhow::ensure!(error.is_none(), "The selected file could not be read");
    result.into_inner().context("The selected file was not provided")?
}
