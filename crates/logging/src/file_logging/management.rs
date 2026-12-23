use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::Context;

use super::worker::{LogWorkerGuard, LogWriter};
use super::{LogRun, is_managed_log_name};

/// The local file logger owns both the active writer and managed log operations.
#[derive(Clone)]
pub struct LogFiles {
    directory: PathBuf,
    writer: Option<LogWriter>,
}

impl LogFiles {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            writer: None,
        }
    }

    pub(crate) fn start_writer(&mut self, run: &LogRun) -> io::Result<(LogWriter, LogWorkerGuard)> {
        let (writer, guard) = LogWriter::start(&self.directory, run)?;
        self.writer = Some(writer.clone());
        Ok((writer, guard))
    }

    pub(crate) fn cleanup(&self) -> io::Result<super::CleanupSummary> {
        self.writer
            .as_ref()
            .ok_or_else(|| io::Error::other("File logging is unavailable"))?
            .cleanup()
    }

    pub(crate) fn status(&self) -> (bool, u64) {
        self.writer.as_ref().map_or((false, 0), |writer| writer.status())
    }

    #[tracing::instrument(skip_all)]
    pub fn clear(&self) -> io::Result<()> {
        if let Some(writer) = &self.writer {
            return writer.clear();
        }
        clear_inactive_logs(&self.directory, None)
    }

    #[tracing::instrument(skip_all)]
    pub fn export(&self, destination: &Path) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(destination.is_dir(), "Export directory is unavailable");
        // Snapshot is ordered after all previously queued writes. Compression runs
        // outside the logging worker so logging can continue during ZIP creation.
        let readers = match &self.writer {
            Some(writer) => writer.snapshot()?,
            None => snapshot(&self.directory)?,
        };
        let mut archive = tempfile::NamedTempFile::new_in(destination).context("Cannot create log archive")?;
        {
            let mut zip = zip::ZipWriter::new(archive.as_file_mut());
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(0o600);
            for (name, mut reader) in readers {
                zip.start_file(name, options)?;
                io::copy(&mut reader, &mut zip).context("Cannot archive log file")?;
            }
            zip.finish().context("Cannot finish log archive")?;
        }
        archive.as_file_mut().flush()?;
        archive.as_file().sync_all()?;
        let name = format!(
            "lianyin_logs_{}_{}.zip",
            chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"),
            uuid::Uuid::now_v7()
        );
        let output = destination.join(name);
        // persist_noclobber uses hard links, which Android shared storage does not support.
        // Copy into an exclusively created output there, removing incomplete output on failure.
        #[cfg(target_os = "android")]
        {
            use std::io::{Seek, SeekFrom};
            let mut target = fs::OpenOptions::new().write(true).create_new(true).open(&output)?;
            let result = (|| -> io::Result<()> {
                archive.as_file_mut().seek(SeekFrom::Start(0))?;
                io::copy(archive.as_file_mut(), &mut target)?;
                target.flush()?;
                target.sync_all()
            })();
            drop(target);
            if let Err(error) = result {
                let _ = fs::remove_file(&output);
                return Err(error).context("Cannot publish log archive");
            }
        }
        #[cfg(not(target_os = "android"))]
        archive
            .persist_noclobber(&output)
            .map_err(|error| error.error)
            .context("Cannot publish log archive")?;
        Ok(output)
    }

    #[cfg(not(target_os = "android"))]
    #[tracing::instrument(skip_all)]
    pub fn open_directory(&self) -> anyhow::Result<()> {
        fs::create_dir_all(&self.directory).context("Log directory is unavailable")?;
        let directory = fs::canonicalize(&self.directory)?;
        #[cfg(target_os = "windows")]
        let mut command = std::process::Command::new("explorer.exe");
        #[cfg(target_os = "macos")]
        let mut command = std::process::Command::new("open");
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let mut command = std::process::Command::new("xdg-open");
        command
            .arg(directory)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        super::worker::dispatch_directory_opener(command)?;
        Ok(())
    }
}

pub(super) fn managed_paths(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        // Do not recurse into directories or follow symbolic links.
        if entry.file_type()?.is_file() && entry.file_name().to_str().is_some_and(is_managed_log_name) {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

pub(super) fn clear_inactive_logs(directory: &Path, active: Option<&Path>) -> io::Result<()> {
    let mut failure = None;
    for path in managed_paths(directory)? {
        if active == Some(path.as_path()) {
            continue;
        }
        if let Err(error) = fs::remove_file(path) {
            if error.kind() != io::ErrorKind::NotFound {
                failure = Some(error);
            }
        }
    }
    failure.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_contains_only_managed_logs_and_never_overwrites() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        fs::write(source.path().join("lianyin.log"), b"first log\n").unwrap();
        fs::write(source.path().join("lianyin.log.1"), b"second log\n").unwrap();
        fs::write(source.path().join("other.log"), b"private unrelated file").unwrap();
        fs::create_dir(source.path().join("lianyin.log.2")).unwrap();
        let logs = LogFiles::new(source.path().to_owned());
        let first = logs.export(destination.path()).unwrap();
        let original = fs::read(&first).unwrap();
        let second = logs.export(destination.path()).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(&first).unwrap(), original);
        let mut zip = zip::ZipArchive::new(File::open(first).unwrap()).unwrap();
        assert_eq!(zip.len(), 2);
        for (name, expected) in [("lianyin.log", "first log\n"), ("lianyin.log.1", "second log\n")] {
            let mut entry = zip.by_name(name).unwrap();
            assert_eq!(entry.compression(), zip::CompressionMethod::Deflated);
            let mut contents = String::new();
            entry.read_to_string(&mut contents).unwrap();
            assert_eq!(contents, expected);
        }
        assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 2);
    }

    #[test]
    fn export_includes_active_log_and_clear_keeps_writer_usable() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let mut logs = LogFiles::new(source.path().to_owned());
        let run = LogRun {
            base_name: "lianyin_2026-09-11_12-00-00".to_owned(),
        };
        let (mut writer, _guard) = logs.start_writer(&run).unwrap();
        writer.write_all(b"before\n").unwrap();
        let path = logs.export(destination.path()).unwrap();
        let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        let mut text = String::new();
        archive
            .by_name("lianyin_2026-09-11_12-00-00.log")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "before\n");
        logs.clear().unwrap();
        writer.write_all(b"after\n").unwrap();
        writer.flush().unwrap();
        assert_eq!(fs::read(run.path(source.path())).unwrap(), b"after\n");
    }

    #[test]
    fn absent_log_directory_is_empty_and_invalid_destination_is_not_created() {
        let root = tempfile::tempdir().unwrap();
        let logs = LogFiles::new(root.path().join("missing-logs"));
        logs.clear().unwrap();
        let invalid = root.path().join("missing-destination");
        assert!(logs.export(&invalid).is_err());
        assert!(!invalid.exists());
        let output = logs.export(root.path()).unwrap();
        assert!(zip::ZipArchive::new(File::open(output).unwrap()).unwrap().is_empty());
    }

    // Host filesystem boundary test: all paths are temporary, with no user data.
    #[cfg(unix)]
    #[test]
    fn log_actions_do_not_follow_symbolic_links() {
        let source = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("private.txt");
        fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, source.path().join("lianyin.log")).unwrap();
        let logs = LogFiles::new(source.path().to_owned());
        logs.clear().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(source.path().join("lianyin.log").is_symlink());
        let path = logs.export(other.path()).unwrap();
        assert!(zip::ZipArchive::new(File::open(path).unwrap()).unwrap().is_empty());
    }
}

pub(super) type LogSnapshot = Vec<(String, io::Take<File>)>;

pub(super) fn snapshot(directory: &Path) -> io::Result<LogSnapshot> {
    managed_paths(directory)?
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| io::Error::other("Log filename is unavailable"))?
                .to_owned();
            let file = File::open(&path)?;
            let len = file.metadata()?.len();
            Ok((name, file.take(len)))
        })
        .collect()
}
