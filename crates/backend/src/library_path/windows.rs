//! WinFsp can expose a drive without registering it with the Mount Manager.
//! GetFinalPathNameByHandle(VOLUME_NAME_DOS), used by std canonicalize, then
//! returns ERROR_UNRECOGNIZED_VOLUME. Resolve the actual NT path and map its
//! device back to a drive with QueryDosDevice, as documented by Microsoft.

use std::{
    ffi::OsString,
    fs::OpenOptions,
    io,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Component, Path, PathBuf, Prefix},
};
use windows_sys::Win32::{
    Foundation::ERROR_INSUFFICIENT_BUFFER,
    Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, GetFinalPathNameByHandleW, QueryDosDeviceW, VOLUME_NAME_NT},
};

pub(super) fn canonicalize_unrecognized_volume(path: &Path) -> io::Result<PathBuf> {
    let file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let resolved = PathBuf::from(wide_name(|buffer| {
        // SAFETY: file owns a live handle; buffer is writable for its supplied length.
        unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                VOLUME_NAME_NT,
            )
        }
    })?);
    let absolute = std::path::absolute(path)?;
    let preferred = absolute.components().find_map(|component| match component {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter.to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    });
    // The common mounted-drive case needs only one lookup. The remaining
    // drives handle a link whose resolved target belongs to another volume.
    for letter in preferred
        .into_iter()
        .chain((b'A'..=b'Z').filter(|letter| Some(*letter) != preferred))
    {
        let name = [u16::from(letter), u16::from(b':'), 0];
        let Ok(device) = wide_name(|buffer| {
            // SAFETY: name is NUL-terminated; buffer is valid for the given length.
            unsafe { QueryDosDeviceW(name.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) }
        }) else {
            continue;
        };
        if let Ok(relative) = resolved.strip_prefix(Path::new(&device)) {
            return Ok(PathBuf::from(format!("{}:\\", char::from(letter))).join(relative));
        }
    }
    Err(io::Error::from_raw_os_error(1005))
}

fn wide_name(mut read: impl FnMut(&mut [u16]) -> u32) -> io::Result<OsString> {
    let mut buffer = vec![0; 512];
    loop {
        let size = read(&mut buffer) as usize;
        if size == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || buffer.len() >= 32768 {
                return Err(error);
            }
            buffer.resize(buffer.len() * 2, 0);
        } else if size >= buffer.len() {
            buffer.resize(size + 1, 0);
        } else {
            let end = buffer[..size].iter().position(|value| *value == 0).unwrap_or(size);
            return Ok(OsString::from_wide(&buffer[..end]));
        }
    }
}
