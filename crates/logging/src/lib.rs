//! Process-owned logging. Hosts keep `LogRuntime` alive through business shutdown;
//! UI and local management clients receive only a cloneable `LogControl`.
mod file_logging;
mod filter;
mod platform;
mod preferences;

pub use file_logging::{CleanupSummary, LogFiles};
use file_logging::{EventOnlyFormat, LogRun, LogWorkerGuard};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{fmt, io, path::PathBuf, str::FromStr, sync::Arc};
use tracing_subscriber::{EnvFilter, Registry, prelude::*, reload};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Off,
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl fmt::Display for LogLevel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Off => "off",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        })
    }
}
impl FromStr for LogLevel {
    type Err = LogError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "error" => Ok(Self::Error),
            "warn" => Ok(Self::Warn),
            "info" => Ok(Self::Info),
            "debug" => Ok(Self::Debug),
            "trace" => Ok(Self::Trace),
            _ => Err(LogError::InvalidLevel),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogSource {
    Default,
    Environment,
    Runtime,
    Saved,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogState {
    /// `None` means a valid custom environment rule is active.
    pub level: Option<LogLevel>,
    pub source: LogSource,
    pub effective_filter: String,
    pub file_output_available: bool,
    pub dropped_records: u64,
    pub reset_on_restart: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum LogError {
    #[error("Expected off, error, warn, info, debug or trace")]
    InvalidLevel,
    #[error("Could not save logging preferences")]
    Preferences(#[from] io::Error),
    #[error("Log bridge was already installed")]
    BridgeAlreadyInstalled,
    #[error("Tracing subscriber was already installed")]
    SubscriberAlreadyInstalled,
    #[error("Invalid logging filter")]
    InvalidFilter(#[source] tracing_subscriber::filter::ParseError),
    #[error("Logging filter is no longer available")]
    Reload(#[source] reload::Error),
}

type FilterHandle = reload::Handle<EnvFilter, Registry>;
struct ControlInner {
    filter: FilterHandle,
    // Receipts stay cheap to read while a preference write is in progress.
    state: Mutex<LogState>,
    // Serializes filter/policy changes without holding the receipt lock over IO.
    mutation: Mutex<()>,
    files: Option<LogFiles>,
    preferences_path: Option<PathBuf>,
}

#[derive(Clone)]
pub struct LogControl {
    inner: Arc<ControlInner>,
}
impl fmt::Debug for LogControl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LogControl")
            .field("state", &self.state())
            .finish()
    }
}
impl LogControl {
    pub fn state(&self) -> LogState {
        let mut state = self.inner.state.lock().clone();
        let (available, dropped) = self.inner.files.as_ref().map_or((false, 0), LogFiles::status);
        state.file_output_available = available;
        state.dropped_records = dropped;
        state
    }

    pub fn set_level(&self, level: LogLevel) -> Result<LogState, LogError> {
        let filter = EnvFilter::try_new(filter::rules(level)).map_err(LogError::InvalidFilter)?;
        let effective_filter = filter.to_string();
        let _mutation = self.inner.mutation.lock();
        let mut state = self.inner.state.lock().clone();
        self.inner.filter.reload(filter).map_err(LogError::Reload)?;
        if !state.reset_on_restart {
            if let Some(path) = &self.inner.preferences_path {
                if let Err(error) = (preferences::Preferences {
                    reset_on_restart: false,
                    level: Some(level),
                })
                .save(path)
                {
                    self.inner
                        .filter
                        .reload(EnvFilter::new(&state.effective_filter))
                        .map_err(LogError::Reload)?;
                    return Err(error.into());
                }
            }
        }
        state.level = Some(level);
        state.source = LogSource::Runtime;
        state.effective_filter = effective_filter;
        let (available, dropped) = self.inner.files.as_ref().map_or((false, 0), LogFiles::status);
        state.file_output_available = available;
        state.dropped_records = dropped;
        *self.inner.state.lock() = state.clone();
        Ok(state)
    }

    /// Persist the restart policy without changing the current filter.
    /// Hosts/UI must call this (and set_level) off the UI thread.
    pub fn set_reset_on_restart(&self, reset: bool) -> Result<LogState, LogError> {
        let _mutation = self.inner.mutation.lock();
        let mut state = self.inner.state.lock().clone();
        if state.reset_on_restart != reset {
            if let Some(path) = &self.inner.preferences_path {
                preferences::Preferences {
                    reset_on_restart: reset,
                    level: state.level,
                }
                .save(path)?;
            }
            state.reset_on_restart = reset;
            *self.inner.state.lock() = state;
        }
        Ok(self.state())
    }

    pub fn files(&self) -> Option<LogFiles> {
        self.inner.files.clone()
    }

    /// Call only after the host has acquired its normal single-instance owner.
    /// The worker orders cleanup with writes and protects the current log part.
    pub fn cleanup(&self) -> io::Result<CleanupSummary> {
        let summary = self
            .inner
            .files
            .as_ref()
            .ok_or_else(|| io::Error::other("File logging is unavailable"))?
            .cleanup()?;
        if summary.failures > 0 {
            tracing::warn!(
                failures = summary.failures,
                "Log retention cleanup had filesystem errors"
            );
        }
        Ok(summary)
    }
}

pub struct LogRuntime {
    control: LogControl,
    guard: Option<LogWorkerGuard>,
}
impl LogRuntime {
    /// Installs the process subscriber and log facade bridge exactly once.
    /// File failures degrade to platform output and do not fail initialization.
    pub fn start(log_dir: PathBuf) -> Result<Self, LogError> {
        Self::start_inner(log_dir, None)
    }

    pub fn start_with_preferences(log_dir: PathBuf, preferences_path: PathBuf) -> Result<Self, LogError> {
        Self::start_inner(log_dir, Some(preferences_path))
    }

    fn start_inner(log_dir: PathBuf, preferences_path: Option<PathBuf>) -> Result<Self, LogError> {
        let preferences = preferences_path
            .as_deref()
            .map(preferences::Preferences::load)
            .transpose();
        let preferences_failed = preferences.is_err();
        let preferences = preferences.unwrap_or_default().unwrap_or_default();
        let environment = std::env::var("RUST_LOG");
        let initial = match &environment {
            Ok(value) => preferences.initial(Some(value)),
            Err(std::env::VarError::NotPresent) => preferences.initial(None),
            Err(std::env::VarError::NotUnicode(_)) => {
                let mut fallback = preferences.initial(None);
                fallback.invalid_environment = true;
                fallback
            }
        };
        // Obtain local time before the logging thread starts.
        let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
        let run = LogRun::new(offset);
        let mut files = LogFiles::new(log_dir.clone());
        let output = std::fs::create_dir_all(&log_dir).and_then(|()| files.start_writer(&run));
        let (writer, guard) = match output {
            Ok((writer, guard)) => (Some(writer), Some(guard)),
            Err(_) => {
                eprintln!("File logging unavailable; continuing with platform logging");
                (None, None)
            }
        };
        let state = LogState {
            level: initial.level,
            source: initial.source,
            effective_filter: initial.filter.to_string(),
            file_output_available: writer.is_some(),
            dropped_records: 0,
            reset_on_restart: preferences.reset_on_restart,
        };
        let (filter, handle) = reload::Layer::new(initial.filter);
        let timer = tracing_subscriber::fmt::time::OffsetTime::new(
            offset,
            time::macros::format_description!(
                "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3][offset_hour sign:mandatory]:[offset_minute]"
            ),
        );
        let file_layer = writer.map(|writer| {
            tracing_subscriber::fmt::layer()
                .event_format(EventOnlyFormat::new(timer))
                .with_ansi(false)
                .with_writer(writer)
        });
        let subscriber = tracing_subscriber::registry().with(filter).with(file_layer);
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let subscriber = subscriber.with(
            tracing_subscriber::fmt::layer()
                .event_format(EventOnlyFormat::new(tracing_subscriber::fmt::time::SystemTime))
                .with_writer(std::io::stderr)
                .with_filter(tracing_subscriber::filter::filter_fn(|metadata| {
                    metadata.fields().field("tracy.frame_mark").is_none()
                })),
        );
        #[cfg(target_os = "android")]
        let subscriber = subscriber.with(
            tracing_subscriber::fmt::layer()
                .event_format(EventOnlyFormat::new(()))
                .with_ansi(false)
                .with_writer(platform::AndroidWriter),
        );
        // Keep the existing iOS output boundary without adding an iOS host.
        #[cfg(target_os = "ios")]
        let subscriber = subscriber.with(tracing_oslog::OsLogger::default());
        #[cfg(any(feature = "tracy", feature = "perf-trace"))]
        let subscriber = subscriber.with(tracing_tracy::TracyLayer::default());

        // Servo logs every complex selector match. With DEBUG enabled for
        // networking alone, millions of rejected records would still enter
        // EnvFilter on the UI thread. Keep explicitly configured runs intact.
        let bridge = tracing_log::LogTracer::builder();
        let bridge = if initial.source == LogSource::Environment {
            bridge
        } else {
            bridge.ignore_crate("selectors::matching")
        };
        bridge.init().map_err(|_| LogError::BridgeAlreadyInstalled)?;
        tracing::subscriber::set_global_default(subscriber).map_err(|_| LogError::SubscriberAlreadyInstalled)?;
        // Initial installation, like reload, must update the facade's fast path.
        use tracing_log::AsLog;
        log::set_max_level(tracing::level_filters::LevelFilter::current().as_log());
        let control = LogControl {
            inner: Arc::new(ControlInner {
                filter: handle,
                state: Mutex::new(state),
                mutation: Mutex::new(()),
                files: Some(files),
                preferences_path,
            }),
        };
        if preferences_failed {
            tracing::warn!("Could not read logging preferences; using defaults");
        }
        if initial.invalid_environment {
            // The default INFO policy permits this one diagnostic; never echo env contents.
            tracing::warn!("Invalid RUST_LOG; using startup logging preferences");
        }
        Ok(Self { control, guard })
    }
    pub fn control(&self) -> LogControl {
        self.control.clone()
    }
    /// The worker guard bounds queue submission to 100 ms and draining to 1 s.
    /// Explicitly call this before process::exit; repeated calls are harmless.
    pub fn shutdown(&mut self) {
        if self.guard.is_some() {
            let dropped = self.control.state().dropped_records;
            if dropped > 0 {
                tracing::warn!(dropped_records = dropped, "File logging queue dropped records");
            }
            drop(self.guard.take());
        }
    }
}
impl Drop for LogRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests;
