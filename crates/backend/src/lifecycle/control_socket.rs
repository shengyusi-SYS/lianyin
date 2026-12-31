//! Synchronous, one-frame exchanges before a runtime exists. A successful
//! activation acknowledges delivery to the inbox, not playback or a visible UI.

use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, channel},
    },
    thread::JoinHandle,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use interprocess::local_socket::{GenericFilePath, Listener, ListenerOptions, Stream, prelude::*};
use lianyin_share::frontend_wake::ForegroundActivation;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tracing::{debug, warn};

use super::{CONTROL_PROTOCOL_VERSION, instance::InstanceOwnerToken, platform_paths};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const OVERWRITE_SPIN_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Serialize, Deserialize)]
struct ControlFrame {
    protocol_version: u32,
    profile_hash: String,
    command: ControlCommand,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum ControlCommand {
    Ping,
    ActivateWindow(ForegroundActivation),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ControlReply {
    Ok,
    Unsupported { reason: String },
    Error { message: String },
}

#[derive(Debug)]
pub(super) enum ContactError {
    Unreachable(String),
    ActivationFailed(String),
    ProtocolMismatch(String),
}

/// Check that the owner speaks this protocol and has the same profile
/// before handing it the user's paths. A hidden launch only checks liveness.
pub(super) fn contact_owner(path: &Path, request: Option<ForegroundActivation>) -> Result<(), ContactError> {
    let send = |command| exchange(path, command).map_err(|err| ContactError::Unreachable(format!("{err:#}")));
    if let ControlReply::Error { message } = send(ControlCommand::Ping)? {
        return Err(rejection(format!("Existing instance ping failed: {message}")));
    }
    let Some(request) = request else {
        return Ok(());
    };
    match send(ControlCommand::ActivateWindow(request))? {
        ControlReply::Ok => Ok(()),
        ControlReply::Unsupported { reason } => Err(ContactError::ActivationFailed(format!(
            "Existing instance does not support ActivateWindow: {reason}"
        ))),
        ControlReply::Error { message } => Err(rejection(format!("Existing instance returned error: {message}"))),
    }
}

fn rejection(message: String) -> ContactError {
    if message.contains("Protocol version mismatch") {
        ContactError::ProtocolMismatch(message)
    } else {
        ContactError::ActivationFailed(message)
    }
}

fn exchange(path: &Path, command: ControlCommand) -> Result<ControlReply> {
    let mut stream = Stream::connect(path.to_fs_name::<GenericFilePath>()?)
        .with_context(|| format!("Failed to connect to control socket at {}", path.display()))?;
    configure_timeouts(&stream);
    write_message(
        &mut stream,
        &ControlFrame {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            profile_hash: platform_paths::profile_hash(),
            command,
        },
    )?;
    read_message(&mut stream)
}

pub(super) struct ControlSocketListener {
    path: PathBuf,
    shutdown: Arc<AtomicBool>,
    handle: JoinHandle<()>,
    done: Receiver<()>,
}

impl ControlSocketListener {
    pub(super) fn start(
        _owner: &InstanceOwnerToken,
        path: PathBuf,
        activate: impl Fn(ForegroundActivation) -> Result<(), String> + Send + 'static,
    ) -> Result<Self> {
        let listener = bind(&path)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let stopping = shutdown.clone();
        let (done_tx, done) = channel();
        let handle = std::thread::Builder::new()
            .name("control-socket".into())
            .spawn(move || {
                while !stopping.load(Ordering::SeqCst) {
                    if let Err(error) = serve_connection(&listener, &stopping, &activate)
                        && !stopping.load(Ordering::SeqCst)
                    {
                        warn!(%error, "Control socket request failed");
                    }
                }
                drop(listener);
                let _ = done_tx.send(());
            })?;
        Ok(Self {
            path,
            shutdown,
            handle,
            done,
        })
    }

    pub(super) fn shutdown(self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Wake a blocking accept. The listener is closed before releasing the profile lock.
        let _ = exchange(&self.path, ControlCommand::Ping);
        if let Err(RecvTimeoutError::Timeout) = self.done.recv_timeout(IO_TIMEOUT) {
            warn!("Control socket listener did not stop before shutdown timeout");
        } else if let Err(error) = self.handle.join() {
            warn!(?error, "Control socket listener thread panicked during shutdown");
        }
    }
}

fn bind(path: &Path) -> Result<Listener> {
    ListenerOptions::new()
        .name(path.to_fs_name::<GenericFilePath>()?)
        .try_overwrite(true)
        .max_spin_time(OVERWRITE_SPIN_TIMEOUT)
        .create_sync()
        .with_context(|| format!("Failed to bind control socket at {}", path.display()))
}

fn serve_connection(
    listener: &Listener,
    stopping: &AtomicBool,
    activate: &dyn Fn(ForegroundActivation) -> Result<(), String>,
) -> Result<()> {
    let mut stream = listener
        .accept()
        .context("Failed to accept control socket connection")?;
    configure_timeouts(&stream);
    let frame: ControlFrame = read_message(&mut stream)?;
    let result = if frame.protocol_version != CONTROL_PROTOCOL_VERSION {
        Err(format!(
            "Protocol version mismatch: expected {CONTROL_PROTOCOL_VERSION}, got {}",
            frame.protocol_version
        ))
    } else if frame.profile_hash != platform_paths::profile_hash() {
        Err("Profile hash mismatch".into())
    } else {
        match frame.command {
            ControlCommand::Ping => Ok(()),
            ControlCommand::ActivateWindow(_) if stopping.load(Ordering::SeqCst) => {
                Err("Owner is shutting down".into())
            }
            ControlCommand::ActivateWindow(request) => activate(request),
        }
    };
    let reply = match result {
        Ok(()) => ControlReply::Ok,
        Err(message) => ControlReply::Error { message },
    };
    write_message(&mut stream, &reply)
}

fn configure_timeouts(stream: &Stream) {
    if let Err(error) = stream.set_recv_timeout(Some(IO_TIMEOUT)) {
        debug!(%error, "Control socket recv timeout unsupported");
    }
    if let Err(error) = stream.set_send_timeout(Some(IO_TIMEOUT)) {
        debug!(%error, "Control socket send timeout unsupported");
    }
}

fn read_message<T: DeserializeOwned>(stream: &mut Stream) -> Result<T> {
    let mut line = String::new();
    let bytes = BufReader::new(stream)
        .read_line(&mut line)
        .context("Failed to read control message")?;
    ensure!(bytes != 0, "Control socket closed before receiving a message");
    serde_json::from_str(&line).context("Failed to parse control message")
}

fn write_message(stream: &mut Stream, message: &impl Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec(message)?;
    bytes.push(b'\n');
    stream.write_all(&bytes).context("Failed to send control message")?;
    stream.flush().context("Failed to flush control socket")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn bind_overwrites_stale_unix_socket_file() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let socket_path = temp_dir.path().join("control.sock");
        let stale_listener = std::os::unix::net::UnixListener::bind(&socket_path).expect("create stale socket file");
        drop(stale_listener);
        assert!(
            socket_path.exists(),
            "stale socket file should remain after listener drop"
        );

        let _socket = bind(&socket_path).expect("owner bind should overwrite stale Unix socket file");
    }
}
