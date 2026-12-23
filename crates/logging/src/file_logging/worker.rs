//! One ordered queue for log writes and management barriers.
use crossbeam_channel::{Receiver, Sender, bounded};
use std::{
    io::{self, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tracing_subscriber::fmt::MakeWriter;

use super::{
    LogRun, ResilientWriter, RunLogWriter,
    management::{LogSnapshot, snapshot},
};

enum Request {
    Write(Vec<u8>),
    Flush(Sender<io::Result<()>>),
    Clear(Sender<io::Result<()>>),
    Snapshot(Sender<io::Result<LogSnapshot>>),
    Cleanup(Sender<io::Result<super::CleanupSummary>>),
    Shutdown(Sender<()>),
}

#[derive(Clone)]
pub(crate) struct LogWriter {
    sender: Sender<Request>,
    dropped: Arc<AtomicU64>,
    available: Arc<AtomicBool>,
}

pub(crate) struct LogWorkerGuard {
    sender: Sender<Request>,
    thread: Option<JoinHandle<()>>,
}

impl LogWriter {
    pub(super) fn start(directory: &Path, run: &LogRun) -> io::Result<(Self, LogWorkerGuard)> {
        let writer = RunLogWriter::new(directory, run)?;
        let available = Arc::new(AtomicBool::new(true));
        let worker_available = available.clone();
        // Preserve the former tracing-appender default queue capacity.
        let (sender, receiver) = bounded(128_000);
        let thread = thread::Builder::new()
            .name("lianyin-log".to_owned())
            .spawn(move || run_worker(receiver, writer, worker_available))?;
        Ok((
            Self {
                sender: sender.clone(),
                dropped: Arc::new(AtomicU64::new(0)),
                available,
            },
            LogWorkerGuard {
                sender,
                thread: Some(thread),
            },
        ))
    }

    fn request<T>(&self, make: impl FnOnce(Sender<io::Result<T>>) -> Request) -> io::Result<T> {
        let (sender, receiver) = bounded(1);
        self.sender.send(make(sender)).map_err(|_| worker_stopped())?;
        receiver.recv().map_err(|_| worker_stopped())?
    }

    pub(super) fn status(&self) -> (bool, u64) {
        (
            self.available.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed),
        )
    }
    pub(super) fn cleanup(&self) -> io::Result<super::CleanupSummary> {
        self.request(Request::Cleanup)
    }
    pub(super) fn clear(&self) -> io::Result<()> {
        self.request(Request::Clear)
    }
    pub(super) fn snapshot(&self) -> io::Result<LogSnapshot> {
        self.request(Request::Snapshot)
    }
}

fn worker_stopped() -> io::Error {
    io::Error::other("Log worker stopped")
}

impl Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // Like the former tracing-appender lossy writer, never block the caller
        // on disk IO or queue capacity. Management requests use reliable sends.
        if self.sender.try_send(Request::Write(bytes.to_vec())).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.request(Request::Flush)
    }
}

impl<'a> MakeWriter<'a> for LogWriter {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn run_worker(receiver: Receiver<Request>, writer: RunLogWriter, available: Arc<AtomicBool>) {
    let mut writer = ResilientWriter::new(writer);
    writer.available = available;
    while let Ok(request) = receiver.recv() {
        match request {
            Request::Write(bytes) => {
                let _ = writer.write_all(&bytes);
            }
            Request::Flush(reply) => {
                let _ = reply.send(writer.flush());
            }
            Request::Clear(reply) => {
                let result = if writer.failed {
                    Err(io::Error::other("File writer failed"))
                } else {
                    writer.inner.clear_logs()
                };
                let _ = reply.send(result);
            }
            Request::Snapshot(reply) => {
                let result = if writer.failed {
                    Err(io::Error::other("File writer failed"))
                } else {
                    writer.inner.flush().and_then(|_| snapshot(&writer.inner.log_dir))
                };
                let _ = reply.send(result);
            }
            Request::Cleanup(reply) => {
                let active = super::run_part_path(&writer.inner.log_dir, &writer.inner.base_name, writer.inner.part);
                let _ = reply.send(Ok(super::cleanup_managed_logs(&writer.inner.log_dir, &active)));
            }
            Request::Shutdown(reply) => {
                let _ = writer.flush();
                let _ = reply.send(());
                break;
            }
        }
    }
    writer.available.store(false, Ordering::Relaxed);
}

impl Drop for LogWorkerGuard {
    fn drop(&mut self) {
        // Bound shutdown if the filesystem is stuck; dropping JoinHandle detaches.
        let (sender, receiver) = bounded(1);
        if self
            .sender
            .send_timeout(Request::Shutdown(sender), Duration::from_millis(100))
            .is_ok()
            && receiver.recv_timeout(Duration::from_secs(1)).is_ok()
        {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(not(target_os = "android"))]
pub(super) fn dispatch_directory_opener(mut command: std::process::Command) -> io::Result<()> {
    let (started, result) = bounded(1);
    thread::Builder::new()
        .name("log-directory-opener".into())
        .spawn(move || match command.spawn() {
            Ok(mut child) => {
                let _ = started.send(Ok(()));
                let _ = child.wait();
            }
            Err(error) => {
                let _ = started.send(Err(error));
            }
        })?;
    result
        .recv()
        .map_err(|_| io::Error::other("Directory opener stopped"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn process_logging_full_queue_counts_loss_without_blocking() {
        let (sender, receiver) = bounded(1);
        let mut writer = LogWriter {
            sender,
            dropped: Arc::new(AtomicU64::new(0)),
            available: Arc::new(AtomicBool::new(true)),
        };
        writer.write_all(b"retained").unwrap();
        writer.write_all(b"dropped").unwrap();
        assert_eq!(writer.status(), (true, 1));
        let Request::Write(bytes) = receiver.recv().unwrap() else {
            panic!("expected first write")
        };
        assert_eq!(bytes, b"retained");
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn queued_clear_and_snapshot_are_ordered_with_log_writes() {
        let directory = tempfile::tempdir().unwrap();
        let run = LogRun {
            base_name: "lianyin_2026-09-11_12-00-00".into(),
        };
        let file_writer = RunLogWriter::new(directory.path(), &run).unwrap();
        let (sender, receiver) = bounded(16);
        let available = Arc::new(AtomicBool::new(true));
        let mut writer = LogWriter {
            sender,
            dropped: Arc::new(AtomicU64::new(0)),
            available: available.clone(),
        };
        // Populate the actual production queue before starting its consumer.
        writer.write_all(b"old record\n").unwrap();
        let (cleared, clear_result) = bounded(1);
        writer.sender.send(Request::Clear(cleared)).unwrap();
        writer.write_all(b"new record\n").unwrap();
        let (snapshotted, snapshot_result) = bounded(1);
        writer.sender.send(Request::Snapshot(snapshotted)).unwrap();
        let thread = thread::spawn(move || run_worker(receiver, file_writer, available));
        clear_result.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        let mut snapshot = snapshot_result.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        assert_eq!(snapshot.len(), 1);
        let mut contents = String::new();
        snapshot[0].1.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, "new record\n");
        drop(writer);
        thread.join().unwrap();
    }
}
