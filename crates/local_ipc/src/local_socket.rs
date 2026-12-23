//! Local byte-stream sockets shared by control IPC and PCM ingress.

use anyhow::{Context, Result};
use interprocess::local_socket::{
    GenericFilePath, ListenerOptions, ToFsName,
    tokio::{Listener, Stream, prelude::*},
};
use std::{
    io,
    path::{Path, PathBuf},
};

fn socket_name(path: &Path) -> Result<interprocess::local_socket::Name<'static>> {
    path.to_fs_name::<GenericFilePath>()
        .map(interprocess::local_socket::Name::into_owned)
        .with_context(|| format!("invalid local socket path '{}'", path.display()))
}

pub struct LocalListener {
    inner: Listener,
    #[cfg_attr(not(unix), allow(dead_code))]
    path: PathBuf,
}

impl LocalListener {
    pub fn bind(path: &Path) -> Result<Self> {
        let listener = ListenerOptions::new()
            .name(socket_name(path)?)
            .try_overwrite(true)
            .create_tokio()
            .with_context(|| format!("failed to bind local socket at '{}'", path.display()))?;
        tighten_socket_permissions(path)?;
        Ok(Self {
            inner: listener,
            path: path.to_path_buf(),
        })
    }

    pub async fn accept(&self) -> io::Result<Stream> {
        self.inner.accept().await
    }
}

#[cfg(unix)]
impl Drop for LocalListener {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(error_kind = ?error.kind(), "Failed to remove local socket artifact");
        }
    }
}

#[cfg(unix)]
fn tighten_socket_permissions(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_mode(0o600);
    std::fs::set_permissions(path, permissions)
}

#[cfg(not(unix))]
fn tighten_socket_permissions(_path: &Path) -> io::Result<()> {
    Ok(())
}

pub async fn connect(path: &Path) -> Result<Stream> {
    Stream::connect(socket_name(path)?)
        .await
        .with_context(|| format!("failed to connect to local socket at '{}'", path.display()))
}
