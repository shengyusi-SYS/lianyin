mod management;
mod worker;
pub use management::LogFiles;
pub(crate) use worker::LogWorkerGuard;

use std::{
    fmt, fs,
    fs::OpenOptions,
    io as std_io,
    io::Write as IoWrite,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use tracing::{Event, Subscriber};
use tracing_log::NormalizeEvent;
use tracing_subscriber::{
    fmt::{
        FmtContext,
        format::{FormatEvent, FormatFields, Writer},
        time::FormatTime,
    },
    registry::LookupSpan,
};

const LEGACY_ACTIVE_LOG_NAME: &str = "lianyin.log";
const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
const MAX_FILES_PER_RUN: usize = 4;
const MAX_DIRECTORY_BYTES: u64 = 256 * 1024 * 1024;
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LogRun {
    base_name: String,
}

impl LogRun {
    pub(crate) fn new(offset: time::UtcOffset) -> Self {
        let timestamp = time::OffsetDateTime::now_utc()
            .to_offset(offset)
            .format(time::macros::format_description!(
                "[year]-[month]-[day]_[hour]-[minute]-[second]"
            ))
            .unwrap_or_else(|_| "1970-01-01_00-00-00".to_string());
        Self {
            base_name: format!(
                "lianyin_{timestamp}_pid-{}_{}",
                std::process::id(),
                uuid::Uuid::new_v4().simple()
            ),
        }
    }

    pub(crate) fn path(&self, log_dir: &Path) -> PathBuf {
        run_part_path(log_dir, &self.base_name, 1)
    }
}

fn run_part_path(log_dir: &Path, base_name: &str, part: usize) -> PathBuf {
    if part == 1 {
        log_dir.join(format!("{base_name}.log"))
    } else {
        log_dir.join(format!("{base_name}_part-{part:03}.log"))
    }
}

pub(crate) struct RunLogWriter {
    log_dir: PathBuf,
    base_name: String,
    part: usize,
    file: fs::File,
    len: usize,
    max_file_bytes: usize,
    max_files: usize,
}

impl RunLogWriter {
    fn clear_logs(&mut self) -> std_io::Result<()> {
        use std_io::{Seek, SeekFrom};
        self.file.flush()?;
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.len = 0;
        let active = run_part_path(&self.log_dir, &self.base_name, self.part);
        management::clear_inactive_logs(&self.log_dir, Some(&active))
    }

    fn new(log_dir: &Path, run: &LogRun) -> std_io::Result<Self> {
        Self::with_limits(log_dir, run, MAX_FILE_BYTES, MAX_FILES_PER_RUN)
    }

    fn with_limits(log_dir: &Path, run: &LogRun, max_file_bytes: usize, max_files: usize) -> std_io::Result<Self> {
        let path = run.path(log_dir);
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Self {
            log_dir: log_dir.to_path_buf(),
            base_name: run.base_name.clone(),
            part: 1,
            file,
            len: 0,
            max_file_bytes,
            max_files: max_files.max(1),
        })
    }

    fn rotate_if_needed(&mut self) -> std_io::Result<()> {
        if self.len < self.max_file_bytes {
            return Ok(());
        }

        let next_part = self.part + 1;
        let next_path = run_part_path(&self.log_dir, &self.base_name, next_part);
        let next_file = OpenOptions::new().write(true).create_new(true).open(next_path)?;

        self.file = next_file;
        self.part = next_part;
        self.len = 0;

        if self.part > self.max_files {
            let expired_part = self.part - self.max_files;
            let _ = fs::remove_file(run_part_path(&self.log_dir, &self.base_name, expired_part));
        }
        Ok(())
    }
}

impl IoWrite for RunLogWriter {
    fn write(&mut self, buffer: &[u8]) -> std_io::Result<usize> {
        self.rotate_if_needed()?;
        self.file.write_all(buffer)?;
        self.len = self.len.saturating_add(buffer.len());
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std_io::Result<()> {
        self.file.flush()
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CleanupSummary {
    pub removed: usize,
    pub failures: usize,
}

#[derive(Debug)]
struct ManagedLog {
    path: PathBuf,
    modified: SystemTime,
    len: u64,
    active: bool,
}

pub(crate) struct ResilientWriter<W> {
    inner: W,
    failed: bool,
    available: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl<W> ResilientWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            failed: false,
            available: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
    }

    fn disable(&mut self) {
        if !self.failed {
            self.failed = true;
            self.available.store(false, std::sync::atomic::Ordering::Relaxed);
            eprintln!("File logging disabled after a writer failure");
        }
    }
}

impl<W: IoWrite> IoWrite for ResilientWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> std_io::Result<usize> {
        if self.failed {
            return Ok(buffer.len());
        }
        match std::panic::catch_unwind(AssertUnwindSafe(|| self.inner.write(buffer))) {
            Ok(Ok(written)) => Ok(written),
            Ok(Err(_)) | Err(_) => {
                self.disable();
                Ok(buffer.len())
            }
        }
    }

    fn flush(&mut self) -> std_io::Result<()> {
        if self.failed {
            return Ok(());
        }
        match std::panic::catch_unwind(AssertUnwindSafe(|| self.inner.flush())) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) | Err(_) => {
                self.disable();
                Ok(())
            }
        }
    }
}

pub(crate) fn cleanup_managed_logs(log_dir: &Path, active_path: &Path) -> CleanupSummary {
    cleanup_managed_logs_with_limits(log_dir, active_path, SystemTime::now(), RETENTION, MAX_DIRECTORY_BYTES)
}

fn cleanup_managed_logs_with_limits(
    log_dir: &Path,
    active_path: &Path,
    now: SystemTime,
    retention: Duration,
    max_directory_bytes: u64,
) -> CleanupSummary {
    let mut summary = CleanupSummary::default();
    let entries = match fs::read_dir(log_dir) {
        Ok(entries) => entries,
        Err(_) => {
            summary.failures += 1;
            return summary;
        }
    };

    let cutoff = now.checked_sub(retention).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut logs = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                summary.failures += 1;
                continue;
            }
        };
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !is_managed_log_name(name) {
            continue;
        }

        let metadata = match entry.metadata() {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => continue,
            Err(_) => {
                summary.failures += 1;
                continue;
            }
        };
        let modified = match metadata.modified() {
            Ok(modified) => modified,
            Err(_) => {
                summary.failures += 1;
                continue;
            }
        };
        let active = path == active_path;
        if !active && modified < cutoff {
            match fs::remove_file(&path) {
                Ok(()) => {
                    summary.removed += 1;
                    continue;
                }
                Err(_) => summary.failures += 1,
            }
        }

        logs.push(ManagedLog {
            path,
            modified,
            len: metadata.len(),
            active,
        });
    }

    let mut total_bytes = logs.iter().map(|log| log.len).sum::<u64>();
    logs.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    for log in logs.into_iter().filter(|log| !log.active) {
        if total_bytes <= max_directory_bytes {
            break;
        }
        match fs::remove_file(&log.path) {
            Ok(()) => {
                total_bytes = total_bytes.saturating_sub(log.len);
                summary.removed += 1;
            }
            Err(_) => summary.failures += 1,
        }
    }

    summary
}

fn is_managed_log_name(name: &str) -> bool {
    if name == LEGACY_ACTIVE_LOG_NAME {
        return true;
    }
    if let Some(suffix) = name.strip_prefix("lianyin.log.") {
        return !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit());
    }

    let Some(stem) = name.strip_prefix("lianyin_").and_then(|name| name.strip_suffix(".log")) else {
        return false;
    };
    let timestamp = if let Some((timestamp, part)) = stem.rsplit_once("_part-") {
        if part.len() < 3
            || !part.bytes().all(|byte| byte.is_ascii_digit())
            || part.parse::<usize>().ok().is_none_or(|part| part < 2)
        {
            return false;
        }
        timestamp
    } else {
        stem
    };
    let timestamp = if let Some((timestamp, identity)) = timestamp.split_once("_pid-") {
        let Some((pid, nonce)) = identity.split_once('_') else {
            return false;
        };
        if pid.is_empty()
            || !pid.bytes().all(|b| b.is_ascii_digit())
            || nonce.len() != 32
            || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return false;
        }
        timestamp
    } else {
        timestamp
    };
    timestamp.len() == 19
        && timestamp.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 | 13 | 16 => byte == b'-',
            10 => byte == b'_',
            _ => byte.is_ascii_digit(),
        })
}

#[derive(Clone, Debug)]
pub(crate) struct EventOnlyFormat<T> {
    timer: T,
}

impl<T> EventOnlyFormat<T> {
    pub(crate) fn new(timer: T) -> Self {
        Self { timer }
    }
}

// The fullscreen scene is unlit and never samples these PBR placeholder
// arrays. Keep all other GL diagnostics, including other view mismatches.
fn known_gles_placeholder(event: &Event<'_>) -> bool {
    use tracing::field::{Field, Visit};
    struct Message(bool);
    impl Visit for Message {
        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "message" {
                self.0 = [
                    "wgpu-hal heuristics assumed that the view dimension will be equal to `D2` rather than `D2Array`.\n",
                    "wgpu-hal heuristics assumed that the view dimension will be equal to `Cube` rather than `CubeArray`.\n",
                ].iter().any(|prefix| value.starts_with(prefix));
            }
        }
        fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
            if field.name() == "message" {
                self.record_str(field, &format!("{value:?}"));
            }
        }
    }
    let mut message = Message(false);
    event.record(&mut message);
    message.0
}

impl<S, N, T> FormatEvent<S, N> for EventOnlyFormat<T>
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
    N: for<'writer> FormatFields<'writer> + 'static,
    T: FormatTime,
{
    fn format_event(&self, context: &FmtContext<'_, S, N>, mut writer: Writer<'_>, event: &Event<'_>) -> fmt::Result {
        let normalized = event.normalized_metadata();
        let metadata = normalized.as_ref().unwrap_or_else(|| event.metadata());
        if metadata.target() == "wgpu_hal::gles" && known_gles_placeholder(event) {
            return Ok(());
        }
        self.timer.format_time(&mut writer)?;
        write!(writer, " {} {}: ", metadata.level(), metadata.target())?;
        // Ordinary spans stay omitted. Only explicitly safe diagnostic contexts
        // accompany failures; high-frequency progress remains event-only.
        if *metadata.level() <= tracing::Level::WARN
            && let Some(scope) = context.event_scope()
        {
            for span in scope.from_root() {
                if span.name() == "diagnostic_context" {
                    let extensions = span.extensions();
                    if let Some(fields) = extensions.get::<tracing_subscriber::fmt::FormattedFields<N>>()
                        && !fields.is_empty()
                    {
                        write!(writer, "[{fields}] ")?;
                    }
                }
            }
        }
        context.field_format().format_fields(writer.by_ref(), event)?;
        writeln!(writer)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{self, Write},
        sync::{Arc, Mutex, MutexGuard},
    };

    use tempfile::TempDir;
    use tracing_subscriber::{fmt::MakeWriter, layer::SubscriberExt};

    use super::*;

    #[test]
    fn clear_logs_preserves_unrelated_files_and_continues_writing() {
        let directory = TempDir::new().unwrap();
        let run = LogRun {
            base_name: "lianyin_2026-09-11_12-00-00".to_string(),
        };
        let mut writer = RunLogWriter::with_limits(directory.path(), &run, 8, 3).unwrap();
        writer.write_all(b"old first\n").unwrap();
        writer.write_all(b"old second\n").unwrap();
        fs::write(directory.path().join("other.log"), b"keep").unwrap();
        fs::create_dir(directory.path().join("lianyin.log.7")).unwrap();
        writer.clear_logs().unwrap();
        writer.write_all(b"new\n").unwrap();
        writer.flush().unwrap();
        assert!(!run.path(directory.path()).exists());
        assert_eq!(
            fs::read(directory.path().join("lianyin_2026-09-11_12-00-00_part-002.log")).unwrap(),
            b"new\n"
        );
        assert_eq!(fs::read(directory.path().join("other.log")).unwrap(), b"keep");
        assert!(directory.path().join("lianyin.log.7").is_dir());
    }

    #[test]
    fn process_logging_runs_never_reuse_files_and_new_names_are_managed() {
        let directory = TempDir::new().unwrap();
        let first = LogRun::new(time::UtcOffset::UTC);
        let second = LogRun::new(time::UtcOffset::UTC);
        let mut writer = RunLogWriter::new(directory.path(), &first).unwrap();
        writer.write_all(b"preserve first run").unwrap();
        writer.flush().unwrap();
        let _second_writer = RunLogWriter::new(directory.path(), &second).unwrap();
        assert_ne!(first.path(directory.path()), second.path(directory.path()));
        assert_eq!(fs::read(first.path(directory.path())).unwrap(), b"preserve first run");
        for entry in fs::read_dir(directory.path()).unwrap() {
            assert!(is_managed_log_name(entry.unwrap().file_name().to_str().unwrap()));
        }
        assert!(RunLogWriter::new(directory.path(), &first).is_err());
    }

    #[test]
    fn managed_names_are_narrowly_matched() {
        assert!(is_managed_log_name("lianyin.log"));
        assert!(is_managed_log_name("lianyin.log.3"));
        assert!(is_managed_log_name("lianyin_2026-07-15_12-34-56.log"));
        assert!(is_managed_log_name("lianyin_2026-07-15_12-34-56_part-002.log"));
        assert!(!is_managed_log_name("other.log"));
        assert!(!is_managed_log_name("lianyin_notes.log"));
        assert!(!is_managed_log_name("lianyin.log.old"));
        assert!(!is_managed_log_name(
            "lianyin.log.20260728T140215+0800-run-a81f-part-001"
        ));
        assert!(!is_managed_log_name("lianyin_2026-07-15_12-34-56_part-2.log"));
    }

    #[test]
    fn cleanup_preserves_active_and_unknown_files_while_enforcing_quota() {
        let directory = TempDir::new().unwrap();
        let active = directory.path().join(LEGACY_ACTIVE_LOG_NAME);
        let archive_one = directory.path().join("lianyin.log.1");
        let archive_two = directory.path().join("lianyin.log.2");
        let unknown = directory.path().join("other.log");
        fs::write(&active, [0_u8; 8]).unwrap();
        fs::write(&archive_one, [1_u8; 8]).unwrap();
        fs::write(&archive_two, [2_u8; 8]).unwrap();
        fs::write(&unknown, [3_u8; 32]).unwrap();

        let summary = cleanup_managed_logs_with_limits(directory.path(), &active, SystemTime::now(), RETENTION, 16);

        assert_eq!(summary.failures, 0);
        assert_eq!(summary.removed, 1);
        assert!(active.exists());
        assert!(unknown.exists());
        assert!(!archive_one.exists());
        assert!(archive_two.exists());
    }

    #[test]
    fn cleanup_removes_expired_managed_logs_only() {
        let directory = TempDir::new().unwrap();
        let active = directory.path().join(LEGACY_ACTIVE_LOG_NAME);
        let archive = directory.path().join("lianyin.log.1");
        let legacy = directory.path().join("lianyin_2026-07-15_12-34-56.log");
        let unknown = directory.path().join("other.log");
        fs::write(&active, b"active").unwrap();
        fs::write(&archive, b"archive").unwrap();
        fs::write(&legacy, b"legacy").unwrap();
        fs::write(&unknown, b"unknown").unwrap();

        let future = SystemTime::now() + RETENTION + Duration::from_secs(1);
        let summary =
            cleanup_managed_logs_with_limits(directory.path(), &active, future, RETENTION, MAX_DIRECTORY_BYTES);

        assert_eq!(
            summary,
            CleanupSummary {
                removed: 2,
                failures: 0
            }
        );
        assert!(active.exists());
        assert!(unknown.exists());
        assert!(!archive.exists());
        assert!(!legacy.exists());
    }

    #[test]
    fn rotating_writer_keeps_complete_buffers_in_bounded_log_parts() {
        let directory = TempDir::new().unwrap();
        let run = LogRun {
            base_name: "lianyin_2026-07-28_14-02-15".to_string(),
        };
        let mut writer = RunLogWriter::with_limits(directory.path(), &run, 8, 3).unwrap();

        for value in [
            b"first-line\n".as_slice(),
            b"second-line\n".as_slice(),
            b"third-line\n".as_slice(),
            b"fourth-line\n".as_slice(),
        ] {
            writer.write_all(value).unwrap();
        }
        writer.flush().unwrap();

        assert!(!run.path(directory.path()).exists());
        assert_eq!(
            fs::read(directory.path().join("lianyin_2026-07-28_14-02-15_part-002.log")).unwrap(),
            b"second-line\n"
        );
        assert_eq!(
            fs::read(directory.path().join("lianyin_2026-07-28_14-02-15_part-003.log")).unwrap(),
            b"third-line\n"
        );
        assert_eq!(
            fs::read(directory.path().join("lianyin_2026-07-28_14-02-15_part-004.log")).unwrap(),
            b"fourth-line\n"
        );
        assert!(fs::read_dir(directory.path()).unwrap().all(|entry| {
            entry
                .unwrap()
                .path()
                .extension()
                .is_some_and(|extension| extension == "log")
        }));
    }

    #[test]
    fn resilient_writer_disables_after_first_failure() {
        struct AlwaysFails(Arc<std::sync::atomic::AtomicUsize>);

        impl io::Write for AlwaysFails {
            fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(io::Error::other("synthetic failure"))
            }

            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("synthetic failure"))
            }
        }

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut writer = ResilientWriter::new(AlwaysFails(calls.clone()));

        assert_eq!(writer.write(b"first").unwrap(), 5);
        assert_eq!(writer.write(b"second").unwrap(), 6);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[derive(Clone, Default)]
    struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

    struct SharedBufferGuard<'a>(MutexGuard<'a, Vec<u8>>);

    impl io::Write for SharedBufferGuard<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'writer> MakeWriter<'writer> for SharedBuffer {
        type Writer = SharedBufferGuard<'writer>;

        fn make_writer(&'writer self) -> Self::Writer {
            SharedBufferGuard(self.0.lock().unwrap())
        }
    }

    #[test]
    fn event_formatter_suppresses_only_known_gles_placeholder_guesses() {
        let output = SharedBuffer::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .event_format(EventOnlyFormat::new(()))
                .with_writer(output.clone())
                .with_ansi(false),
        );
        tracing::subscriber::with_default(subscriber, || {
            tracing::error!(target: "wgpu_hal::gles", "wgpu-hal heuristics assumed that the view dimension will be equal to `D2` rather than `D2Array`.\nplaceholder details");
            tracing::error!(target: "wgpu_hal::gles", "wgpu-hal heuristics assumed that the view dimension will be equal to `Cube` rather than `CubeArray`.\nplaceholder details");
            tracing::error!(target: "wgpu_hal::gles", "texture allocation failed");
            tracing::error!(target: "other", "wgpu-hal heuristics assumed that the view dimension will be equal to `D2` rather than `D2Array`.\nkeep other targets");
        });
        let rendered = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert!(!rendered.contains("placeholder details"), "{rendered}");
        assert!(rendered.contains("texture allocation failed"));
        assert!(rendered.contains("keep other targets"));
    }

    #[test]
    fn event_formatter_keeps_opted_in_failure_context_only() {
        let output = SharedBuffer::default();
        let layer = tracing_subscriber::fmt::layer()
            .event_format(EventOnlyFormat::new(()))
            .with_writer(output.clone())
            .with_ansi(false);
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            let private = tracing::info_span!("private_span", password = "secret");
            let _private = private.enter();
            let span = tracing::info_span!(
                "diagnostic_context",
                operation_id = "test-operation",
                stage = "metadata"
            );
            let _entered = span.enter();
            tracing::info!("progress");
            tracing::warn!("read timed out");
        });
        let rendered = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        let warning = rendered.lines().find(|line| line.contains("read timed out")).unwrap();
        assert!(
            warning.contains("test-operation") && warning.contains("metadata"),
            "{rendered}"
        );
        assert!(
            !rendered
                .lines()
                .find(|line| line.contains("progress"))
                .unwrap()
                .contains("test-operation")
        );
        assert!(!rendered.contains("password") && !rendered.contains("secret"));
    }

    #[test]
    fn event_formatter_does_not_expand_span_names_or_fields() {
        let output = SharedBuffer::default();
        let layer = tracing_subscriber::fmt::layer()
            .event_format(EventOnlyFormat::new(()))
            .with_writer(output.clone())
            .with_ansi(false);
        let subscriber = tracing_subscriber::registry().with(layer);

        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("private_span", remote_id = "secret-node");
            let _entered = span.enter();
            tracing::info!(status = 200, "completed");
        });

        let rendered = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert!(rendered.contains("status=200"));
        assert!(rendered.contains("completed"));
        assert!(!rendered.contains("run_id"));
        assert!(!rendered.contains("private_span"));
        assert!(!rendered.contains("secret-node"));
        assert!(!rendered.contains("remote_id"));
    }
}
