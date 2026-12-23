use lianyin_share::frontend_wake::FrontendWakeHandle;
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver as StdReceiver, channel as std_channel},
};
use std::thread::JoinHandle;
use std::time::Duration;
use tracing::{debug, warn};

use super::instance::InstanceOwnerToken;

/// Current control‑protocol version.
///
/// Both sides of the control socket must agree on this value; a mismatch
/// causes the connection to be closed without leaking profile details.
pub const CONTROL_PROTOCOL_VERSION: u32 = 1;
const CONTROL_SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(2);
const CONTROL_SOCKET_OVERWRITE_SPIN_TIMEOUT: Duration = Duration::from_millis(200);

// ━━ Control frame types ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// A single command frame sent over the local control socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlFrame {
    /// Protocol version – must match [`CONTROL_PROTOCOL_VERSION`].
    pub protocol_version: u32,
    /// Hash of the profile / data directory, used to prevent cross‑profile
    /// communication.
    pub profile_hash: String,
    /// The command to execute.
    pub command: ControlCommand,
}

/// Commands that a second instance can send to the existing owner.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum ControlCommand {
    /// Health‑check – verifies the owner is alive and speaking the same
    /// protocol version.
    Ping,
    /// Request the owner to bring its window to the foreground.
    ActivateWindow,
}

/// Replies from the owning instance back to the second instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ControlReply {
    /// Command executed successfully.
    Ok,
    /// The owner does not support this command (e.g. ActivateWindow on
    /// Wayland may degrade).
    Unsupported {
        /// Human‑readable explanation.
        reason: String,
    },
    /// The owner encountered an error processing the command.
    Error {
        /// Human‑readable error message.
        message: String,
    },
}

// ━━ ControlSocket trait ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Local control channel between two instances on the same machine.
///
/// Desktop implementations use `interprocess` (Unix‑domain sockets on
/// macOS/Linux, named pipes on Windows); Android uses an in‑process stub.
/// Tests inject [`MockControlSocket`].
pub trait ControlSocket: Send {
    /// Create a new listening socket bound to `path`.
    fn bind(path: &str) -> anyhow::Result<Self>
    where
        Self: Sized;

    /// Block until a client connects, then read and return the first
    /// [`ControlFrame`] they send.
    fn accept(&mut self) -> anyhow::Result<ControlFrame>;

    /// Send a [`ControlReply`] back to the connected client.
    fn reply(&mut self, reply: ControlReply) -> anyhow::Result<()>;

    /// Connect to an existing listening socket at `path`.
    fn connect(path: &str) -> anyhow::Result<Self>
    where
        Self: Sized;

    /// Send a [`ControlFrame`] to the listening owner and wait for the
    /// [`ControlReply`].
    fn send(&mut self, frame: &ControlFrame) -> anyhow::Result<ControlReply>;
}

pub trait ControlCommandHandler: Send + Sync + 'static {
    fn activate_window(&self) -> Result<(), String>;
}

#[derive(Debug, Clone)]
pub struct ForegroundActivationSender {
    sender: crossbeam_channel::Sender<()>,
    wake: Option<FrontendWakeHandle>,
}

impl ForegroundActivationSender {
    pub fn new(sender: crossbeam_channel::Sender<()>) -> Self {
        Self { sender, wake: None }
    }

    pub fn with_wake(sender: crossbeam_channel::Sender<()>, wake: FrontendWakeHandle) -> Self {
        Self {
            sender,
            wake: Some(wake),
        }
    }
}

impl ControlCommandHandler for ForegroundActivationSender {
    fn activate_window(&self) -> Result<(), String> {
        self.sender
            .send(())
            .map_err(|error| format!("failed to queue foreground activation request: {error}"))?;

        if let Some(wake) = &self.wake
            && let Err(error) = wake.wake()
        {
            warn!(%error, "failed to wake frontend for foreground activation");
        }

        Ok(())
    }
}

pub struct ControlSocketListener {
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    wake: Option<Box<dyn FnOnce() + Send>>,
    done_rx: StdReceiver<()>,
}

impl ControlSocketListener {
    pub fn shutdown(mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(wake) = self.wake.take() {
            wake();
        }
        if self.done_rx.recv_timeout(CONTROL_SOCKET_IO_TIMEOUT).is_ok() {
            if let Some(handle) = self.handle.take()
                && let Err(error) = handle.join()
            {
                warn!(?error, "Control socket listener thread panicked during shutdown");
            }
        } else {
            warn!("Control socket listener did not stop before shutdown timeout");
        }
    }
}

pub fn spawn_control_socket_listener<H>(
    _owner_token: &InstanceOwnerToken,
    path: String,
    handler: H,
) -> anyhow::Result<ControlSocketListener>
where
    H: ControlCommandHandler,
{
    spawn_control_socket_listener_with_socket::<InterprocessControlSocket, H>(path, handler)
}

pub fn spawn_control_socket_listener_with_socket<S, H>(
    path: String,
    handler: H,
) -> anyhow::Result<ControlSocketListener>
where
    S: ControlSocket + 'static,
    H: ControlCommandHandler,
{
    let mut socket = S::bind(&path)?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let task_shutdown = shutdown.clone();
    let (done_tx, done_rx) = std_channel();
    let wake_path = path.clone();
    let wake = Box::new(move || {
        let frame = ControlFrame {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            profile_hash: super::platform_paths::profile_hash(),
            command: ControlCommand::Ping,
        };
        if let Ok(mut socket) = S::connect(&wake_path) {
            let _ = socket.send(&frame);
        }
    });
    let handle = std::thread::spawn(move || {
        loop {
            if task_shutdown.load(Ordering::SeqCst) {
                break;
            }
            match socket.accept() {
                Ok(frame) => {
                    if task_shutdown.load(Ordering::SeqCst) {
                        let _ = socket.reply(ControlReply::Ok);
                        break;
                    }
                    let reply = handle_control_frame(&handler, frame);
                    if let Err(error) = socket.reply(reply) {
                        warn!(error = %error, "Failed to reply on control socket");
                    }
                }
                Err(error) => {
                    if task_shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    warn!(error = %error, "Control socket accept failed");
                }
            }
        }
        debug!("Control socket listener stopped");
        let _ = done_tx.send(());
    });

    Ok(ControlSocketListener {
        shutdown,
        handle: Some(handle),
        wake: Some(wake),
        done_rx,
    })
}

fn handle_control_frame(handler: &dyn ControlCommandHandler, frame: ControlFrame) -> ControlReply {
    match frame.command {
        ControlCommand::Ping => ControlReply::Ok,
        ControlCommand::ActivateWindow => match handler.activate_window() {
            Ok(()) => ControlReply::Ok,
            Err(message) => ControlReply::Error { message },
        },
    }
}

// ━━ MockControlSocket (for tests) ━━━━━━━━━━━━━━━━━━━━━━━━━━

/// In‑memory mock that echoes back the command it receives.
#[derive(Debug)]
pub struct MockControlSocket {
    /// When `None`, this socket is in "server" mode and will return the next
    /// frame pushed via `set_next_frame`.  When `Some`, this socket is in
    /// "client" mode and will return the stored reply.
    mode: MockSocketMode,
}

#[derive(Debug)]
enum MockSocketMode {
    Server {
        /// Frame that `accept()` will return.
        next_frame: Option<ControlFrame>,
        /// Reply that was last sent via `reply()`.
        last_reply: Option<ControlReply>,
    },
    Client {
        /// Reply that `send()` will return.
        stored_reply: Option<ControlReply>,
    },
}

impl MockControlSocket {
    /// Create a new mock in server mode.
    pub fn new_server() -> Self {
        Self {
            mode: MockSocketMode::Server {
                next_frame: None,
                last_reply: None,
            },
        }
    }

    /// Set the frame that the next `accept()` call will return.
    pub fn set_next_frame(&mut self, frame: ControlFrame) {
        if let MockSocketMode::Server { next_frame, .. } = &mut self.mode {
            *next_frame = Some(frame);
        }
    }

    /// Get the last reply sent via `reply()`.
    pub fn last_reply(&self) -> Option<&ControlReply> {
        if let MockSocketMode::Server { last_reply, .. } = &self.mode {
            last_reply.as_ref()
        } else {
            None
        }
    }
}

impl ControlSocket for MockControlSocket {
    fn bind(_path: &str) -> anyhow::Result<Self> {
        Ok(Self::new_server())
    }

    fn accept(&mut self) -> anyhow::Result<ControlFrame> {
        match &mut self.mode {
            MockSocketMode::Server { next_frame, .. } => next_frame
                .take()
                .ok_or_else(|| anyhow::anyhow!("MockControlSocket: no frame set for accept()")),
            MockSocketMode::Client { .. } => {
                anyhow::bail!("MockControlSocket: accept() called on client‑mode socket")
            }
        }
    }

    fn reply(&mut self, reply: ControlReply) -> anyhow::Result<()> {
        match &mut self.mode {
            MockSocketMode::Server { last_reply, .. } => {
                *last_reply = Some(reply);
                Ok(())
            }
            MockSocketMode::Client { .. } => {
                anyhow::bail!("MockControlSocket: reply() called on client‑mode socket")
            }
        }
    }

    fn connect(_path: &str) -> anyhow::Result<Self> {
        Ok(Self {
            mode: MockSocketMode::Client { stored_reply: None },
        })
    }

    fn send(&mut self, frame: &ControlFrame) -> anyhow::Result<ControlReply> {
        match &mut self.mode {
            MockSocketMode::Client { stored_reply } => {
                if frame.protocol_version != CONTROL_PROTOCOL_VERSION {
                    return Ok(ControlReply::Error {
                        message: format!(
                            "Protocol version mismatch: expected {CONTROL_PROTOCOL_VERSION}, got {}",
                            frame.protocol_version
                        ),
                    });
                }
                // In mock mode, always return Ok for Ping, Ok for ActivateWindow.
                let reply = match &frame.command {
                    ControlCommand::Ping => ControlReply::Ok,
                    ControlCommand::ActivateWindow => ControlReply::Ok,
                };
                *stored_reply = Some(reply.clone());
                Ok(reply)
            }
            MockSocketMode::Server { .. } => {
                anyhow::bail!("MockControlSocket: send() called on server‑mode socket")
            }
        }
    }
}

// ━━ InterprocessControlSocket (desktop) ━━━━━━━━━━━━━━━━━━━━━

/// Concrete control socket using `interprocess` local sockets.
///
/// On macOS/Linux this uses Unix-domain sockets; on Windows it uses named
/// pipes.  Each frame is a single JSON line terminated by `\n`.
#[derive(Debug)]
pub struct InterprocessControlSocket {
    inner: PlatformSocket,
}

#[derive(Debug)]
enum PlatformSocket {
    Server {
        listener: interprocess::local_socket::Listener,
        stream: Option<interprocess::local_socket::Stream>,
    },
    Client {
        stream: interprocess::local_socket::Stream,
    },
}

impl InterprocessControlSocket {
    fn configure_timeouts(stream: &interprocess::local_socket::Stream) {
        use interprocess::local_socket::traits::Stream as _;

        if let Err(error) = stream.set_recv_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT)) {
            debug!(error = %error, "Control socket recv timeout unsupported");
        }
        if let Err(error) = stream.set_send_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT)) {
            debug!(error = %error, "Control socket send timeout unsupported");
        }
    }

    /// Read one JSON-line frame from a stream.
    fn read_frame(stream: &mut interprocess::local_socket::Stream) -> anyhow::Result<ControlFrame> {
        use std::io::{BufRead, BufReader};

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| anyhow::anyhow!("Failed to read from control socket: {e}"))?;

        if line.is_empty() {
            anyhow::bail!("Control socket closed (empty read)");
        }

        serde_json::from_str::<ControlFrame>(line.trim())
            .map_err(|e| anyhow::anyhow!("Failed to parse control frame: {e}"))
    }

    /// Write one JSON-line frame to a stream.
    fn write_reply(stream: &mut interprocess::local_socket::Stream, reply: &ControlReply) -> anyhow::Result<()> {
        use std::io::Write;

        let mut json = serde_json::to_string(reply)?;
        json.push('\n');
        stream
            .write_all(json.as_bytes())
            .map_err(|e| anyhow::anyhow!("Failed to write to control socket: {e}"))?;
        stream
            .flush()
            .map_err(|e| anyhow::anyhow!("Failed to flush control socket: {e}"))?;

        Ok(())
    }
}

impl ControlSocket for InterprocessControlSocket {
    fn bind(path: &str) -> anyhow::Result<Self> {
        use interprocess::local_socket::{GenericFilePath, ListenerOptions, ToFsName};

        let name = path
            .to_fs_name::<GenericFilePath>()
            .map_err(|e| anyhow::anyhow!("Invalid control socket path '{path}': {e}"))?;
        let listener = ListenerOptions::new()
            .name(name)
            .try_overwrite(true)
            .max_spin_time(CONTROL_SOCKET_OVERWRITE_SPIN_TIMEOUT)
            .create_sync()
            .map_err(|e| anyhow::anyhow!("Failed to bind control socket at {path}: {e}"))?;

        Ok(Self {
            inner: PlatformSocket::Server { listener, stream: None },
        })
    }

    fn accept(&mut self) -> anyhow::Result<ControlFrame> {
        use interprocess::local_socket::traits::Listener;

        match &mut self.inner {
            PlatformSocket::Server { listener, stream } => {
                let accepted = listener
                    .accept()
                    .map_err(|e| anyhow::anyhow!("Failed to accept control socket connection: {e}"))?;

                let mut s = accepted;
                Self::configure_timeouts(&s);
                let frame = Self::read_frame(&mut s)?;

                if frame.protocol_version != CONTROL_PROTOCOL_VERSION {
                    let reply = ControlReply::Error {
                        message: format!(
                            "Protocol version mismatch: expected {CONTROL_PROTOCOL_VERSION}, got {}",
                            frame.protocol_version
                        ),
                    };
                    let _ = Self::write_reply(&mut s, &reply);
                    anyhow::bail!("Rejected connection: protocol version mismatch");
                }

                let expected_hash = super::platform_paths::profile_hash();
                if frame.profile_hash != expected_hash {
                    let reply = ControlReply::Error {
                        message: "Profile hash mismatch".into(),
                    };
                    let _ = Self::write_reply(&mut s, &reply);
                    anyhow::bail!("Rejected connection: profile hash mismatch");
                }

                *stream = Some(s);
                Ok(frame)
            }
            PlatformSocket::Client { .. } => {
                anyhow::bail!("accept() called on client-mode socket")
            }
        }
    }

    fn reply(&mut self, reply: ControlReply) -> anyhow::Result<()> {
        match &mut self.inner {
            PlatformSocket::Server { stream, .. } => {
                let s = stream
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("reply() called before accept()"))?;
                Self::write_reply(s, &reply)
            }
            PlatformSocket::Client { .. } => {
                anyhow::bail!("reply() called on client-mode socket")
            }
        }
    }

    fn connect(path: &str) -> anyhow::Result<Self> {
        use interprocess::local_socket::traits::Stream;
        use interprocess::local_socket::{GenericFilePath, ToFsName};

        let name = path
            .to_fs_name::<GenericFilePath>()
            .map_err(|e| anyhow::anyhow!("Invalid control socket path '{path}': {e}"))?;
        let stream = interprocess::local_socket::Stream::connect(name)
            .map_err(|e| anyhow::anyhow!("Failed to connect to control socket at {path}: {e}"))?;
        Self::configure_timeouts(&stream);

        Ok(Self {
            inner: PlatformSocket::Client { stream },
        })
    }

    fn send(&mut self, frame: &ControlFrame) -> anyhow::Result<ControlReply> {
        match &mut self.inner {
            PlatformSocket::Client { stream } => {
                // Send frame as JSON line
                use std::io::Write;
                let mut json = serde_json::to_string(frame)?;
                json.push('\n');
                stream
                    .write_all(json.as_bytes())
                    .map_err(|e| anyhow::anyhow!("Failed to send control frame: {e}"))?;
                stream
                    .flush()
                    .map_err(|e| anyhow::anyhow!("Failed to flush control socket: {e}"))?;

                // Read reply
                Self::read_frame_reply(stream)
            }
            PlatformSocket::Server { .. } => {
                anyhow::bail!("send() called on server-mode socket")
            }
        }
    }
}

impl InterprocessControlSocket {
    /// Read a ControlReply from a stream (used by client send).
    fn read_frame_reply(stream: &mut interprocess::local_socket::Stream) -> anyhow::Result<ControlReply> {
        use std::io::BufRead;

        let mut reader = std::io::BufReader::new(stream);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| anyhow::anyhow!("Failed to read control reply: {e}"))?;

        if line.is_empty() {
            anyhow::bail!("Control socket closed while waiting for reply");
        }

        serde_json::from_str::<ControlReply>(line.trim())
            .map_err(|e| anyhow::anyhow!("Failed to parse control reply: {e}"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::frontend_wake::FrontendWakeHandle;

    struct TestControlCommandHandler {
        activation_result: Result<(), String>,
    }

    impl ControlCommandHandler for TestControlCommandHandler {
        fn activate_window(&self) -> Result<(), String> {
            self.activation_result.clone()
        }
    }

    #[test]
    fn control_frame_serde_roundtrip() {
        let frame = ControlFrame {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            profile_hash: "abc123".into(),
            command: ControlCommand::Ping,
        };

        let json = serde_json::to_string(&frame).expect("serialize");
        let back: ControlFrame = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(back.protocol_version, CONTROL_PROTOCOL_VERSION);
        assert_eq!(back.profile_hash, "abc123");
        matches!(back.command, ControlCommand::Ping);
    }

    #[test]
    fn control_reply_serde_roundtrip() {
        let reply = ControlReply::Ok;
        let json = serde_json::to_string(&reply).expect("serialize");
        let back: ControlReply = serde_json::from_str(&json).expect("deserialize");
        matches!(back, ControlReply::Ok);

        let reply = ControlReply::Unsupported {
            reason: "wayland".into(),
        };
        let json = serde_json::to_string(&reply).expect("serialize");
        let back: ControlReply = serde_json::from_str(&json).expect("deserialize");
        assert!(matches!(back, ControlReply::Unsupported { .. }));
    }

    #[test]
    fn mock_socket_ping_pong() {
        let mut server = MockControlSocket::bind("/tmp/mock.sock").expect("bind");
        server.set_next_frame(ControlFrame {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            profile_hash: "test".into(),
            command: ControlCommand::Ping,
        });

        let frame = server.accept().expect("accept");
        matches!(frame.command, ControlCommand::Ping);

        server.reply(ControlReply::Ok).expect("reply");
        assert!(matches!(server.last_reply(), Some(ControlReply::Ok)));
    }

    #[test]
    fn mock_socket_client_send() {
        let mut client = MockControlSocket::connect("/tmp/mock.sock").expect("connect");

        let reply = client
            .send(&ControlFrame {
                protocol_version: CONTROL_PROTOCOL_VERSION,
                profile_hash: "test".into(),
                command: ControlCommand::ActivateWindow,
            })
            .expect("send");

        matches!(reply, ControlReply::Ok);
    }

    #[test]
    fn foreground_activation_succeeds_when_wake_callback_missing() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let wake = FrontendWakeHandle::default();
        let sender = ForegroundActivationSender::with_wake(tx, wake);

        assert!(sender.activate_window().is_ok());
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn mock_socket_protocol_mismatch() {
        let mut client = MockControlSocket::connect("/tmp/mock.sock").expect("connect");

        let reply = client
            .send(&ControlFrame {
                protocol_version: 999,
                profile_hash: "test".into(),
                command: ControlCommand::Ping,
            })
            .expect("send");

        assert!(matches!(reply, ControlReply::Error { .. }));
    }

    #[test]
    fn control_frame_handler_maps_activate_window_success_and_failure() {
        let ok_handler = TestControlCommandHandler {
            activation_result: Ok(()),
        };
        let reply = handle_control_frame(
            &ok_handler,
            ControlFrame {
                protocol_version: CONTROL_PROTOCOL_VERSION,
                profile_hash: "test".into(),
                command: ControlCommand::ActivateWindow,
            },
        );
        assert!(matches!(reply, ControlReply::Ok));

        let failing_handler = TestControlCommandHandler {
            activation_result: Err("window unavailable".to_string()),
        };
        let reply = handle_control_frame(
            &failing_handler,
            ControlFrame {
                protocol_version: CONTROL_PROTOCOL_VERSION,
                profile_hash: "test".into(),
                command: ControlCommand::ActivateWindow,
            },
        );
        assert!(matches!(reply, ControlReply::Error { message } if message == "window unavailable"));
    }

    #[cfg(unix)]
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

        let socket_path = socket_path.to_string_lossy().to_string();
        let _socket = <InterprocessControlSocket as ControlSocket>::bind(&socket_path)
            .expect("owner bind should overwrite stale Unix socket file");
    }
}
