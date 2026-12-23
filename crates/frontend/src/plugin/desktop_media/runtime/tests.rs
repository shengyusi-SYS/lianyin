use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Instant;

use anyhow::anyhow;
use lianyin_share::frontend_wake::FrontendWakeHandle;
use tokio::sync::mpsc::unbounded_channel;

use super::*;

#[test]
fn desktop_media_runtime_stage_retry_uses_one_five_thirty_second_backoff() {
    let mut retry = StageRetry::default();
    let now = Instant::now();
    assert_eq!(retry.record_failure(now), Duration::from_secs(1));
    assert_eq!(retry.record_failure(now), Duration::from_secs(5));
    assert_eq!(retry.record_failure(now), Duration::from_secs(30));
    assert_eq!(retry.record_failure(now), Duration::from_secs(30));
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_file_url_syntax_converts_drive_percent_encoding_and_unc_without_io() {
    assert_eq!(
        parse_windows_file_url("file:///C:/Music/A%20B/%E6%AD%8C.webp").unwrap(),
        PathBuf::from(r"C:\Music\A B\歌.webp")
    );
    assert_eq!(
        parse_windows_file_url("file://server/share/cover.webp").unwrap(),
        PathBuf::from(r"\\server\share\cover.webp")
    );
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_loader_uses_injected_access_probe() {
    let cover = PathBuf::from(r"C:\fixture\封 面.webp");
    let url = "file:///C:/fixture/%E5%B0%81%20%E9%9D%A2.webp";
    assert_eq!(
        validate_windows_artwork_path(url, |path| {
            (path == cover)
                .then_some(())
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        })
        .unwrap(),
        cover
    );
    assert!(
        validate_windows_artwork_path(url, |_| { Err(std::io::Error::from(std::io::ErrorKind::NotFound)) }).is_err()
    );
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_errors_classify_missing_denied_and_other_without_io() {
    use std::io::{Error, ErrorKind};

    let url = "file:///C:/fixture/cover.webp";
    assert_eq!(
        validate_windows_artwork_path(url, |_| Err(Error::from(ErrorKind::NotFound)))
            .expect_err("missing artwork")
            .to_string(),
        "artwork_missing"
    );
    assert_eq!(
        validate_windows_artwork_path(url, |_| Err(Error::from(ErrorKind::PermissionDenied)))
            .expect_err("denied artwork")
            .to_string(),
        "artwork_access_denied"
    );
    assert_eq!(
        validate_windows_artwork_path(url, |_| Err(Error::from(ErrorKind::Other)))
            .expect_err("other artwork error")
            .to_string(),
        "platform_artwork_failed"
    );

    use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_FILE_NOT_FOUND};
    use windows::core::HRESULT;
    assert_eq!(
        windows_artwork_hresult_category(E_ACCESSDENIED),
        "artwork_access_denied"
    );
    assert_eq!(
        windows_artwork_hresult_category(HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0)),
        "artwork_missing"
    );
    assert_eq!(
        windows_artwork_hresult_category(HRESULT(0x80004005_u32 as i32)),
        "platform_artwork_failed"
    );
}

#[cfg(target_os = "windows")]
fn desktop_media_runtime_windows_artwork_test_webp(width: u32, height: u32) -> Vec<u8> {
    let rgba_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .expect("synthetic WebP dimensions must fit usize");
    assert!(
        (rgba_len as u64) <= WINDOWS_ARTWORK_MAX_DECODED_BYTES,
        "synthetic WebP fixture exceeded decoded output budget"
    );
    let rgba = vec![0x7f; rgba_len];
    let mut webp = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
        .encode(&rgba, width, height, image::ExtendedColorType::Rgba8)
        .expect("synthetic RGBA pixels should encode as lossless WebP");
    webp
}

#[cfg(target_os = "windows")]
struct WindowsArtworkTestRoGuard;

#[cfg(target_os = "windows")]
impl WindowsArtworkTestRoGuard {
    fn initialize() -> windows::core::Result<Self> {
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsArtworkTestRoGuard {
    fn drop(&mut self) {
        use windows::Win32::System::WinRT::RoUninitialize;

        unsafe { RoUninitialize() };
    }
}

// JUSTIFY(default/T0): generated pixels exercise only the bounded in-memory transcoding
// contract; no filesystem or WinRT resource is accessed.
#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_transcode_returns_png_for_valid_input() {
    let webp = desktop_media_runtime_windows_artwork_test_webp(1, 1);
    let png = transcode_windows_artwork_to_png(&webp).expect("valid artwork should transcode to PNG");

    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .expect("transcoded bytes should decode as PNG");
    assert_eq!((decoded.width(), decoded.height()), (1, 1));
}

// JUSTIFY(default/T1): this exercises one WinRT in-memory stream boundary on the test
// thread with balanced runtime initialization; it does not access files or SMTC state.
#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_stream_roundtrips_png_bytes() {
    use image::ImageEncoder as _;
    use windows::Storage::Streams::DataReader;

    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[0x10, 0x20, 0x30, 0xff], 1, 1, image::ExtendedColorType::Rgba8)
        .expect("synthetic RGBA pixel should encode as PNG");
    let _ro_guard = WindowsArtworkTestRoGuard::initialize().expect("test thread should initialize WinRT MTA");

    let (stream, _stream_reference) =
        write_windows_artwork_png_stream(&png).expect("PNG bytes should be written to an in-memory WinRT stream");

    let input = stream.GetInputStreamAt(0).expect("stream should open from offset zero");
    let reader = DataReader::CreateDataReader(&input).expect("input stream should create a data reader");
    let byte_count = u32::try_from(png.len()).expect("test PNG length should fit u32");
    let loaded = reader
        .LoadAsync(byte_count)
        .expect("PNG read should start")
        .join()
        .expect("PNG read should complete");
    assert_eq!(loaded, byte_count);
    let mut actual = vec![0_u8; loaded as usize];
    reader
        .ReadBytes(&mut actual)
        .expect("loaded PNG bytes should be readable");
    assert_eq!(actual, png);
    reader.Close().expect("data reader should close");
    stream.Close().expect("in-memory stream should close");
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_transcode_rejects_oversized_input() {
    let input = vec![0_u8; WINDOWS_ARTWORK_MAX_BYTES + 1];

    assert_eq!(
        transcode_windows_artwork_to_png(&input)
            .expect_err("oversized artwork must be rejected")
            .to_string(),
        "artwork_too_large"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_transcode_rejects_oversized_dimension() {
    let webp = desktop_media_runtime_windows_artwork_test_webp(WINDOWS_ARTWORK_MAX_DIMENSION + 1, 1);

    assert_eq!(
        transcode_windows_artwork_to_png(&webp)
            .expect_err("oversized artwork dimensions must be rejected")
            .to_string(),
        "artwork_too_large"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_transcode_classifies_corrupt_input() {
    assert_eq!(
        transcode_windows_artwork_to_png(b"not-an-image")
            .expect_err("corrupt artwork must fail decoding")
            .to_string(),
        "artwork_decode_failed"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_dimension_limit_is_exactly_1024() {
    assert_eq!(WINDOWS_ARTWORK_MAX_DIMENSION, 1024);
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_animated_input_is_rejected_deterministically() {
    validate_windows_artwork_is_static(false).expect("static artwork should be accepted");
    assert_eq!(
        validate_windows_artwork_is_static(true)
            .expect_err("animated artwork must be rejected")
            .to_string(),
        "artwork_decode_failed"
    );
}

// JUSTIFY(default/T0): the generic lease state is a deterministic in-memory container;
// these checks do not acquire a platform artwork resource.
#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_lease_set_waits_for_commit_then_promotes() {
    let mut state = WindowsArtworkLeaseState::new(Some("committed"));
    state.stage_set("pending");

    assert_eq!(state.committed(), Some(&"committed"));
    assert_eq!(state.pending(), Some(&WindowsPendingArtwork::Set("pending")));

    state.commit();

    assert_eq!(state.committed(), Some(&"pending"));
    assert_eq!(state.pending(), None);
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_lease_clear_waits_for_commit_then_releases() {
    let mut state = WindowsArtworkLeaseState::new(Some("committed"));
    state.stage_clear();

    assert_eq!(state.committed(), Some(&"committed"));
    assert_eq!(state.pending(), Some(&WindowsPendingArtwork::Clear));

    state.commit();

    assert_eq!(state.committed(), None);
    assert_eq!(state.pending(), None);
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_lease_same_key_reuses_pending_set() {
    let mut state = WindowsArtworkLeaseState::new(None::<(&str, u8)>);
    state.stage_set(("cover-a", 7));

    assert_eq!(state.reusable(|lease| lease.0 == "cover-a"), Some(&("cover-a", 7)));
    assert_eq!(state.reusable(|lease| lease.0 == "cover-b"), None);
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_lease_same_key_reuses_committed_set() {
    let mut state = WindowsArtworkLeaseState::new(None::<(&str, u8)>);
    state.stage_set(("cover-a", 7));
    state.commit();

    assert_eq!(state.reusable(|lease| lease.0 == "cover-a"), Some(&("cover-a", 7)));
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_artwork_lease_two_owned_sets_need_commit_before_new() {
    let committed_only = WindowsArtworkLeaseState::new(Some("committed-a"));
    assert!(!committed_only.needs_commit_before_new());

    let mut pending_only = WindowsArtworkLeaseState::new(None);
    pending_only.stage_set("pending-b");
    assert!(!pending_only.needs_commit_before_new());

    let mut clearing = WindowsArtworkLeaseState::new(Some("committed-a"));
    clearing.stage_clear();
    assert!(!clearing.needs_commit_before_new());

    let mut replacing = WindowsArtworkLeaseState::new(Some("committed-a"));
    replacing.stage_set("pending-b");
    assert!(replacing.needs_commit_before_new());
}

#[test]
fn desktop_media_runtime_platform_event_log_category_never_contains_open_uri_payload() {
    let secret = "https://example.invalid/private?token=secret";
    let event = MediaControlEvent::OpenUri(secret.to_string());

    let category = platform_event_log_category(&event);

    assert_eq!(category, "open_uri");
    assert!(!category.contains(secret));
}

#[cfg(target_os = "windows")]
#[derive(Default)]
struct PlannedMediaSink {
    calls: Arc<Mutex<Vec<&'static str>>>,
    fail_base: bool,
    fail_playback: bool,
    fail_artwork: bool,
    artwork_error: Option<&'static str>,
    fail_clear: bool,
}

#[cfg(target_os = "windows")]
impl MediaControlSink for PlannedMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn replace_base_metadata(&mut self, _metadata: &DesktopMediaBaseMetadata) -> Result<()> {
        self.calls.lock().expect("planned calls lock").push("base");
        if self.fail_base {
            return Err(anyhow!("platform_metadata_failed"));
        }
        Ok(())
    }

    fn set_artwork(&mut self, _artwork: Option<&str>) -> Result<()> {
        self.calls.lock().expect("planned calls lock").push("artwork");
        if let Some(category) = self.artwork_error {
            return Err(anyhow!(category));
        }
        if self.fail_artwork {
            return Err(anyhow!("platform_artwork_failed"));
        }
        Ok(())
    }

    fn set_playback(&mut self, _playback: DesktopMediaPlaybackFields) -> Result<()> {
        self.calls.lock().expect("planned calls lock").push("playback");
        if self.fail_playback {
            return Err(anyhow!("platform_playback_failed"));
        }
        Ok(())
    }

    fn clear_all(&mut self) -> Result<()> {
        self.calls.lock().expect("planned calls lock").push("clear");
        if self.fail_clear {
            return Err(anyhow!("platform_clear_failed"));
        }
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "windows")]
#[derive(Default)]
struct MutableFailureMediaSink {
    fail_base: Arc<AtomicBool>,
    fail_playback: Arc<AtomicBool>,
    fail_artwork: Arc<AtomicBool>,
}

#[cfg(target_os = "windows")]
impl MediaControlSink for MutableFailureMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn replace_base_metadata(&mut self, _metadata: &DesktopMediaBaseMetadata) -> Result<()> {
        if self.fail_base.load(Ordering::SeqCst) {
            Err(anyhow!("platform_metadata_failed"))
        } else {
            Ok(())
        }
    }

    fn set_artwork(&mut self, _artwork: Option<&str>) -> Result<()> {
        if self.fail_artwork.load(Ordering::SeqCst) {
            Err(anyhow!("platform_artwork_failed"))
        } else {
            Ok(())
        }
    }

    fn set_playback(&mut self, _playback: DesktopMediaPlaybackFields) -> Result<()> {
        if self.fail_playback.load(Ordering::SeqCst) {
            Err(anyhow!("platform_playback_failed"))
        } else {
            Ok(())
        }
    }

    fn clear_all(&mut self) -> Result<()> {
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn desktop_media_runtime_test_snapshot(seed: &str) -> DesktopMediaSnapshot {
    DesktopMediaSnapshot {
        title: format!("Song {seed}"),
        artist: format!("Artist {seed}"),
        album: Some(format!("Album {seed}")),
        duration_ms: Some(180_000),
        position_ms: Some(42_000),
        playback_state: Some(PlaybackState::Playing),
        progress_held: false,
        cover_url: Some("file:///C:/fixture/cover.webp".to_string()),
        zone_id: format!("zone-{seed}"),
        playback_source: None,
        music_id: None,
        cover_hash: Some(format!("cover-{seed}")),
    }
}

#[cfg(target_os = "windows")]
fn desktop_media_runtime_test_desired(generation: u64, snapshot: &DesktopMediaSnapshot) -> DesktopMediaDesiredSnapshot {
    use lianyin_share::structs::player_state::AuthorityLifecyclePhase;

    DesktopMediaDesiredSnapshot {
        session_key: MvpDesktopMediaSessionKey {
            attempt_key: MvpDesktopMediaAttemptKey {
                control_authority_revision: generation,
                local_generation: generation,
                target: crate::zone_test_support::target(snapshot.zone_id.clone()),
                remote: None,
                authority_phase: AuthorityLifecyclePhase::Active,
            },
            content_identity: crate::plugin::desktop_media::session::DesktopMediaContentIdentity::Music(
                snapshot.music_id.clone().unwrap_or_default(),
            ),
            play_cursor: None,
            entry: None,
        },
        metadata: base_metadata_from_snapshot(snapshot),
        playback: playback_fields_from_snapshot(snapshot),
        cover_url: snapshot.cover_url.clone(),
    }
}

// JUSTIFY(default/T0): the Windows cfg selects an in-memory state contract only; the fake
// performs no IO/COM/sleep and is fast and parallel-safe under nextest.
#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_fully_applied_requires_current_desired_base_and_playback_content() {
    fn ready_runtime(
        fail_base: Arc<AtomicBool>,
        fail_playback: Arc<AtomicBool>,
    ) -> (DesktopMediaRuntime, DesktopMediaDesiredSnapshot) {
        let mut runtime = DesktopMediaRuntime::ready(Box::new(MutableFailureMediaSink {
            fail_base,
            fail_playback,
            fail_artwork: Arc::new(AtomicBool::new(false)),
        }));
        let snapshot = desktop_media_runtime_test_snapshot("same-session");
        let desired = desktop_media_runtime_test_desired(1, &snapshot);
        runtime
            .publish_desired_snapshot_at(&desired, Instant::now())
            .expect("initial desired publish");
        assert!(runtime.ready_session_fully_applied(&desired.session_key));
        (runtime, desired)
    }

    let fail_base = Arc::new(AtomicBool::new(false));
    let (mut base_runtime, mut changed_base) = ready_runtime(Arc::clone(&fail_base), Arc::new(AtomicBool::new(false)));
    fail_base.store(true, Ordering::SeqCst);
    changed_base.metadata.title = "Changed title".to_string();
    base_runtime
        .publish_desired_snapshot_at(&changed_base, Instant::now())
        .expect("independent stage failure remains retryable");
    assert!(!base_runtime.ready_session_fully_applied(&changed_base.session_key));

    let fail_playback = Arc::new(AtomicBool::new(false));
    let (mut playback_runtime, mut changed_playback) =
        ready_runtime(Arc::new(AtomicBool::new(false)), Arc::clone(&fail_playback));
    fail_playback.store(true, Ordering::SeqCst);
    changed_playback.playback.position_ms = Some(99_000);
    playback_runtime
        .publish_desired_snapshot_at(&changed_playback, Instant::now())
        .expect("independent stage failure remains retryable");
    assert!(!playback_runtime.ready_session_fully_applied(&changed_playback.session_key));
}

#[cfg(target_os = "windows")]
fn system_media_command_envelope_ready_runtime() -> (
    DesktopMediaRuntime,
    DesktopMediaDesiredSnapshot,
    Arc<AtomicBool>,
    Arc<AtomicBool>,
    Arc<AtomicBool>,
) {
    let fail_base = Arc::new(AtomicBool::new(false));
    let fail_playback = Arc::new(AtomicBool::new(false));
    let fail_artwork = Arc::new(AtomicBool::new(false));
    let mut runtime = DesktopMediaRuntime::ready(Box::new(MutableFailureMediaSink {
        fail_base: fail_base.clone(),
        fail_playback: fail_playback.clone(),
        fail_artwork: fail_artwork.clone(),
    }));
    let desired = desktop_media_runtime_test_desired(1, &desktop_media_runtime_test_snapshot("token"));
    runtime.publish_desired_snapshot_at(&desired, Instant::now()).unwrap();
    assert_eq!(runtime.accepted_session_key().as_ref(), Some(&desired.session_key));
    (runtime, desired, fail_base, fail_playback, fail_artwork)
}

// JUSTIFY(default/T1): in-memory fake sink and retry deadlines; no IO/COM/sleep/global state.
#[cfg(target_os = "windows")]
#[test]
fn system_media_command_envelope_base_failure_revokes_and_exact_retry_restores_token() {
    let (mut runtime, mut desired, fail_base, _, _) = system_media_command_envelope_ready_runtime();
    fail_base.store(true, Ordering::SeqCst);
    desired.metadata.title = "changed".to_string();
    runtime.publish_desired_snapshot_at(&desired, Instant::now()).unwrap();
    assert!(runtime.accepted_session_key().is_none());
    let deadline = runtime
        .take_retry_deadlines_to_schedule()
        .into_iter()
        .find(|token| token.stage == DesktopMediaRetryStage::Publish(DesktopMediaPublishStage::Base))
        .unwrap();
    fail_base.store(false, Ordering::SeqCst);
    runtime.handle_retry_deadline_at(deadline.clone(), deadline.next_at);
    assert_eq!(runtime.accepted_session_key().as_ref(), Some(&desired.session_key));
}

// JUSTIFY(default/T1): in-memory fake sink and retry deadlines; no IO/COM/sleep/global state.
#[cfg(target_os = "windows")]
#[test]
fn system_media_command_envelope_playback_failure_revokes_and_exact_retry_restores_token() {
    let (mut runtime, mut desired, _, fail_playback, _) = system_media_command_envelope_ready_runtime();
    fail_playback.store(true, Ordering::SeqCst);
    desired.playback.position_ms = Some(88_000);
    runtime.publish_desired_snapshot_at(&desired, Instant::now()).unwrap();
    assert!(runtime.accepted_session_key().is_none());
    let deadline = runtime
        .take_retry_deadlines_to_schedule()
        .into_iter()
        .find(|token| token.stage == DesktopMediaRetryStage::Publish(DesktopMediaPublishStage::Playback))
        .unwrap();
    fail_playback.store(false, Ordering::SeqCst);
    runtime.handle_retry_deadline_at(deadline.clone(), deadline.next_at);
    assert_eq!(runtime.accepted_session_key().as_ref(), Some(&desired.session_key));
}

// JUSTIFY(default/T1): artwork dirtiness is isolated behind an in-memory fake sink.
#[cfg(target_os = "windows")]
#[test]
fn system_media_command_envelope_artwork_only_failure_retains_token() {
    let (mut runtime, mut desired, _, _, fail_artwork) = system_media_command_envelope_ready_runtime();
    fail_artwork.store(true, Ordering::SeqCst);
    desired.cover_url = Some("file:///C:/fixture/changed.webp".to_string());
    runtime.publish_desired_snapshot_at(&desired, Instant::now()).unwrap();
    assert_eq!(runtime.accepted_session_key().as_ref(), Some(&desired.session_key));
}

// JUSTIFY(default/T1): clear and Drop use only an in-memory fake sink and recoverable token store.
#[cfg(target_os = "windows")]
#[test]
fn system_media_command_envelope_clear_and_drop_revoke_before_lifecycle_end() {
    let (mut runtime, desired, _, _, _) = system_media_command_envelope_ready_runtime();
    let store = runtime.accepted_tokens.clone();
    runtime.clear_at(Instant::now()).unwrap();
    assert!(store.current().is_none());
    runtime.publish_desired_snapshot_at(&desired, Instant::now()).unwrap();
    assert!(store.current().is_some());
    drop(runtime);
    assert!(store.current().is_none());
}

// JUSTIFY(default/T1): session rotation is observed through one in-memory fake sink/token store.
#[cfg(target_os = "windows")]
#[test]
fn system_media_command_envelope_session_transition_replaces_old_token() {
    let (mut runtime, first, _, _, _) = system_media_command_envelope_ready_runtime();
    let second = desktop_media_runtime_test_desired(2, &desktop_media_runtime_test_snapshot("next-token"));
    runtime.publish_desired_snapshot_at(&second, Instant::now()).unwrap();
    assert_ne!(first.session_key, second.session_key);
    assert_eq!(runtime.accepted_session_key().as_ref(), Some(&second.session_key));
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_base_failure_still_attempts_playback_and_artwork() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = PlannedMediaSink {
        calls: Arc::clone(&calls),
        fail_base: true,
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = desktop_media_runtime_test_snapshot("a");
    let key = desktop_media_runtime_test_desired(1, &snapshot);

    runtime
        .publish_desired_snapshot_at(&key, Instant::now())
        .expect("independent publication");

    assert_eq!(
        calls.lock().expect("planned calls lock").as_slice(),
        ["base", "playback", "artwork"]
    );
    assert!(runtime.base_applied_key.is_none());
    assert!(runtime.playback_applied_key.is_some());
    assert!(runtime.artwork_applied_key.is_some());
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_playback_and_artwork_failures_preserve_base_success() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = PlannedMediaSink {
        calls: Arc::clone(&calls),
        fail_playback: true,
        fail_artwork: true,
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = desktop_media_runtime_test_snapshot("a");
    let key = desktop_media_runtime_test_desired(1, &snapshot);

    runtime
        .publish_desired_snapshot_at(&key, Instant::now())
        .expect("independent publication");

    assert!(runtime.base_applied_key.is_some());
    assert!(runtime.playback_applied_key.is_none());
    assert!(runtime.artwork_applied_key.is_none());
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_repeated_snapshot_schedules_one_generation_bound_retry() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = PlannedMediaSink {
        calls,
        fail_base: true,
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = desktop_media_runtime_test_snapshot("a");
    let key = desktop_media_runtime_test_desired(1, &snapshot);
    let now = Instant::now();

    runtime
        .publish_desired_snapshot_at(&key, now)
        .expect("first publication");
    let first = runtime.take_retry_deadlines_to_schedule();
    runtime
        .publish_desired_snapshot_at(&key, now)
        .expect("repeat publication");

    assert_eq!(first.len(), 1);
    assert!(runtime.take_retry_deadlines_to_schedule().is_empty());
    assert_eq!(first[0].owner_generation, runtime.platform_publish_generation);
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_session_change_rotates_generation_and_rejects_old_deadline() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = PlannedMediaSink {
        calls: Arc::clone(&calls),
        fail_base: true,
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let first_snapshot = desktop_media_runtime_test_snapshot("a");
    let first_key = desktop_media_runtime_test_desired(1, &first_snapshot);
    let now = Instant::now();
    runtime
        .publish_desired_snapshot_at(&first_key, now)
        .expect("first publication");
    let stale = runtime.take_retry_deadlines_to_schedule().remove(0);
    let old_generation = runtime.platform_publish_generation;

    let next_snapshot = desktop_media_runtime_test_snapshot("b");
    let next_key = desktop_media_runtime_test_desired(2, &next_snapshot);
    runtime
        .publish_desired_snapshot_at(&next_key, now)
        .expect("new publication");
    calls.lock().expect("planned calls lock").clear();
    runtime.handle_retry_deadline_at(stale, now + Duration::from_secs(1));

    assert!(runtime.platform_publish_generation > old_generation);
    assert!(calls.lock().expect("planned calls lock").is_empty());
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_clear_failure_stays_clearing_and_success_invalidates_applied_keys() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = PlannedMediaSink {
        calls,
        fail_clear: true,
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = desktop_media_runtime_test_snapshot("a");
    let key = desktop_media_runtime_test_desired(1, &snapshot);
    let now = Instant::now();
    runtime.publish_desired_snapshot_at(&key, now).expect("publication");

    assert!(runtime.clear_at(now).is_err());
    assert_eq!(runtime.publication_state, DesktopMediaPublicationState::Clearing);
    assert!(runtime.base_applied_key.is_some());
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_clear_success_invalidates_keys_and_forces_ordered_rebuild() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = PlannedMediaSink {
        calls: Arc::clone(&calls),
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = desktop_media_runtime_test_snapshot("a");
    let key = desktop_media_runtime_test_desired(1, &snapshot);
    let now = Instant::now();

    runtime
        .publish_desired_snapshot_at(&key, now)
        .expect("initial publication");
    runtime.clear_at(now).expect("clear succeeds");
    assert!(runtime.base_applied_key.is_none());
    assert!(runtime.playback_applied_key.is_none());
    assert!(runtime.artwork_applied_key.is_none());
    runtime
        .publish_desired_snapshot_at(&key, now)
        .expect("rebuild publication");

    assert_eq!(
        calls.lock().expect("planned calls lock").as_slice(),
        ["base", "playback", "artwork", "clear", "base", "playback", "artwork"]
    );
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_first_empty_ready_clear_runs_once() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = PlannedMediaSink {
        calls: Arc::clone(&calls),
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let now = Instant::now();

    runtime.clear_at(now).expect("initial clear");
    runtime.clear_at(now).expect("deduplicated clear");

    assert_eq!(calls.lock().expect("planned calls lock").as_slice(), ["clear"]);
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_same_generation_old_attempt_does_not_run_current_retry() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = PlannedMediaSink {
        calls: Arc::clone(&calls),
        fail_base: true,
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = desktop_media_runtime_test_snapshot("a");
    let key = desktop_media_runtime_test_desired(1, &snapshot);
    let now = Instant::now();
    runtime
        .publish_desired_snapshot_at(&key, now)
        .expect("initial publication");
    let first = runtime.take_retry_deadlines_to_schedule().remove(0);
    runtime.handle_retry_deadline_at(first.clone(), now + Duration::from_secs(1));
    let second = runtime.take_retry_deadlines_to_schedule().remove(0);
    assert!(second.attempt > first.attempt);
    calls.lock().expect("planned calls lock").clear();

    runtime.handle_retry_deadline_at(first, now + Duration::from_secs(10));

    assert!(calls.lock().expect("planned calls lock").is_empty());
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_paused_snapshot_retries_at_deadline() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = PlannedMediaSink {
        calls: Arc::clone(&calls),
        fail_base: true,
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let mut snapshot = desktop_media_runtime_test_snapshot("a");
    snapshot.playback_state = Some(PlaybackState::Paused);
    let key = desktop_media_runtime_test_desired(1, &snapshot);
    let now = Instant::now();
    runtime
        .publish_desired_snapshot_at(&key, now)
        .expect("paused publication");
    let token = runtime.take_retry_deadlines_to_schedule().remove(0);

    runtime.handle_retry_deadline_at(token, now + Duration::from_secs(1));

    assert_eq!(
        calls
            .lock()
            .expect("planned calls lock")
            .iter()
            .filter(|call| **call == "base")
            .count(),
        2
    );
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_reattach_uses_a_new_platform_publish_generation() {
    let first = DesktopMediaRuntime::ready(Box::new(PlannedMediaSink::default()));
    let second = DesktopMediaRuntime::ready(Box::new(PlannedMediaSink::default()));

    assert!(second.platform_publish_generation > first.platform_publish_generation);
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_artwork_recovery_deterministic_failures_clear_rebuild_once_and_stabilize() {
    for category in [
        "invalid_file_url",
        "artwork_missing",
        "artwork_access_denied",
        "artwork_too_large",
        "artwork_decode_failed",
    ] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let sink = PlannedMediaSink {
            calls: Arc::clone(&calls),
            artwork_error: Some(category),
            ..Default::default()
        };
        let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
        let snapshot = desktop_media_runtime_test_snapshot(category);
        let desired = desktop_media_runtime_test_desired(1, &snapshot);
        let now = Instant::now();
        runtime
            .publish_desired_snapshot_at(&desired, now)
            .expect("deterministic artwork recovery");
        runtime
            .publish_desired_snapshot_at(&desired, now)
            .expect("suppressed artwork publication is stable");

        assert_eq!(
            calls.lock().expect("planned calls lock").as_slice(),
            ["base", "playback", "artwork", "clear", "base", "playback"],
            "{category} must clear and rebuild exactly once"
        );
        assert_eq!(runtime.publication_state, DesktopMediaPublicationState::Published);
        assert_eq!(runtime.accepted_session_key().as_ref(), Some(&desired.session_key));
        assert_eq!(
            runtime
                .last_desired_snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.cover_url.as_ref()),
            None,
            "the ready platform snapshot must not retain the rejected artwork"
        );
        assert!(runtime.suppressed_artwork_key.is_some());
        assert!(runtime.take_retry_deadlines_to_schedule().is_empty());
    }
}

// JUSTIFY(default/T0): matching uses only exact in-memory suppression keys and derived
// file URLs; it performs no file access, COM, network, sleep, or process-global mutation.
#[cfg(target_os = "windows")]
#[test]
fn desktop_media_artwork_recovery_remote_cover_releases_only_exact_suppression_once() {
    let cover_hash = "remote-cover-match";
    let cover_url = super::super::session::file_url_from_path(&super::super::session::cover_path_from_hash(cover_hash))
        .expect("cover file URL");
    let sink = PlannedMediaSink {
        artwork_error: Some("artwork_missing"),
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = desktop_media_runtime_test_snapshot("remote-cover");
    let mut desired = desktop_media_runtime_test_desired(1, &snapshot);
    desired.cover_url = Some(cover_url);
    runtime
        .publish_desired_snapshot_at(&desired, Instant::now())
        .expect("establish suppressed artwork");

    assert!(!runtime.release_suppressed_artwork_for_downloaded(&["other-cover".to_string()]));
    assert!(runtime.suppressed_artwork_key.is_some());
    assert!(runtime.release_suppressed_artwork_for_downloaded(&[cover_hash.to_string()]));
    assert!(runtime.suppressed_artwork_key.is_none());
    assert!(
        !runtime.release_suppressed_artwork_for_downloaded(&[cover_hash.to_string()]),
        "one matching download may trigger only one retry"
    );
}

// JUSTIFY(default/T1): exact artwork removal is exercised through one in-memory sink;
// no COM, file IO, sleeps, network, or shared process state are used.
#[cfg(target_os = "windows")]
#[test]
fn desktop_media_artwork_recovery_some_to_none_clears_once_rebuilds_and_stabilizes() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = PlannedMediaSink {
        calls: Arc::clone(&calls),
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = desktop_media_runtime_test_snapshot("remove-artwork");
    let mut desired = desktop_media_runtime_test_desired(1, &snapshot);
    let now = Instant::now();
    runtime
        .publish_desired_snapshot_at(&desired, now)
        .expect("initial publication with artwork");
    calls.lock().expect("planned calls lock").clear();

    desired.cover_url = None;
    runtime
        .publish_desired_snapshot_at(&desired, now)
        .expect("artwork removal recovery");
    runtime
        .publish_desired_snapshot_at(&desired, now)
        .expect("stable artwork-free publication");

    assert_eq!(
        calls.lock().expect("planned calls lock").as_slice(),
        ["clear", "base", "playback"],
        "Some-to-None must clear once, rebuild base/playback once, and never loop"
    );
    assert_eq!(runtime.publication_state, DesktopMediaPublicationState::Published);
    assert_eq!(runtime.last_desired_snapshot.as_ref(), Some(&desired));
    assert_eq!(runtime.accepted_session_key().as_ref(), Some(&desired.session_key));
    assert!(runtime.take_retry_deadlines_to_schedule().is_empty());
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_windows_update_plan_preserves_duration_and_commits_artwork_and_clear() {
    let base = DesktopMediaBaseMetadata {
        title: "Song".to_string(),
        artist: "Artist".to_string(),
        album: Some("Album".to_string()),
        duration_ms: Some(180_000),
    };
    let state = WindowsSmtcOwnedState {
        base: Some(base.clone()),
        playback: Some(DesktopMediaPlaybackFields {
            playback_state: PlaybackState::Playing,
            progress_held: false,
            position_ms: Some(42_000),
        }),
        artwork: Some(PathBuf::from(r"C:\fixture\cover.webp")),
    };

    let base_plan = windows_smtc_update_plan(DesktopMediaPublishStage::Base, &state);
    let playback_plan = windows_smtc_update_plan(DesktopMediaPublishStage::Playback, &state);
    assert!(base_plan.contains(&WindowsSmtcOperation::SetTimeline {
        duration_ms: Some(180_000),
        position_ms: Some(42_000),
    }));
    assert!(playback_plan.contains(&WindowsSmtcOperation::SetTimeline {
        duration_ms: Some(180_000),
        position_ms: Some(42_000),
    }));
    assert_eq!(
        windows_smtc_update_plan(DesktopMediaPublishStage::Artwork, &state).last(),
        Some(&WindowsSmtcOperation::CommitDisplay)
    );
    assert_eq!(
        windows_smtc_update_plan(DesktopMediaPublishStage::Clear, &state),
        vec![
            WindowsSmtcOperation::SetPlayback(PlaybackState::Stopped),
            WindowsSmtcOperation::ClearAll,
            WindowsSmtcOperation::SetPlaybackTypeMusic,
            WindowsSmtcOperation::SetTimeline {
                duration_ms: Some(0),
                position_ms: Some(0),
            },
            WindowsSmtcOperation::CommitDisplay,
        ]
    );
}

struct FakeMediaSink;

#[cfg(not(target_os = "windows"))]
impl MediaControlSink for FakeMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn set_playback(&mut self, _playback: MediaPlayback) -> Result<()> {
        Ok(())
    }

    fn set_metadata(&mut self, _metadata: MediaMetadata<'_>) -> Result<()> {
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl MediaControlSink for FakeMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn replace_base_metadata(&mut self, _metadata: &DesktopMediaBaseMetadata) -> Result<()> {
        Ok(())
    }

    fn set_artwork(&mut self, _artwork: Option<&str>) -> Result<()> {
        Ok(())
    }

    fn set_playback(&mut self, _playback: DesktopMediaPlaybackFields) -> Result<()> {
        Ok(())
    }

    fn clear_all(&mut self) -> Result<()> {
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

fn fake_media_sink() -> Box<dyn MediaControlSink> {
    Box::new(FakeMediaSink)
}

fn counting_wake_bus() -> (DesktopWakeBus, Arc<AtomicUsize>) {
    let bus = DesktopWakeBus::new(FrontendWakeHandle::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    bus.register_callback(move || {
        observed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    (bus, calls)
}

#[derive(Default)]
struct RecordingMediaSink {
    capabilities: Arc<Mutex<Vec<SystemMediaCapabilities>>>,
    fail_capabilities: Arc<AtomicBool>,
    calls: Arc<Mutex<Vec<&'static str>>>,
}

#[cfg(not(target_os = "windows"))]
impl MediaControlSink for RecordingMediaSink {
    fn set_capabilities(&mut self, capabilities: SystemMediaCapabilities) -> Result<()> {
        self.capabilities.lock().unwrap().push(capabilities);
        if self.fail_capabilities.swap(false, Ordering::SeqCst) {
            return Err(anyhow!("platform_capabilities_failed"));
        }
        Ok(())
    }

    fn set_playback(&mut self, _playback: MediaPlayback) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("playback");
        Ok(())
    }

    fn set_metadata(&mut self, _metadata: MediaMetadata<'_>) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("metadata");
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl MediaControlSink for RecordingMediaSink {
    fn set_capabilities(&mut self, capabilities: SystemMediaCapabilities) -> Result<()> {
        self.capabilities.lock().unwrap().push(capabilities);
        if self.fail_capabilities.swap(false, Ordering::SeqCst) {
            return Err(anyhow!("platform_capabilities_failed"));
        }
        Ok(())
    }

    fn replace_base_metadata(&mut self, _metadata: &DesktopMediaBaseMetadata) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("metadata");
        Ok(())
    }

    fn set_artwork(&mut self, _artwork: Option<&str>) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("artwork");
        Ok(())
    }

    fn set_playback(&mut self, _playback: DesktopMediaPlaybackFields) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("playback");
        Ok(())
    }

    fn clear_all(&mut self) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("clear");
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

struct PlaybackFailsOnceMediaSink {
    calls: Arc<Mutex<Vec<&'static str>>>,
    playback_failures_remaining: Arc<Mutex<usize>>,
}

#[cfg(not(target_os = "windows"))]
impl MediaControlSink for PlaybackFailsOnceMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn set_playback(&mut self, _playback: MediaPlayback) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("playback");
        let mut failures_remaining = self.playback_failures_remaining.lock().expect("playback failures lock");
        if *failures_remaining > 0 {
            *failures_remaining -= 1;
            return Err(anyhow!("playback publish failed"));
        }
        Ok(())
    }

    fn set_metadata(&mut self, _metadata: MediaMetadata<'_>) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("metadata");
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl MediaControlSink for PlaybackFailsOnceMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn replace_base_metadata(&mut self, _metadata: &DesktopMediaBaseMetadata) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("metadata");
        Ok(())
    }

    fn set_artwork(&mut self, _artwork: Option<&str>) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("artwork");
        Ok(())
    }

    fn set_playback(&mut self, _playback: DesktopMediaPlaybackFields) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("playback");
        let mut failures_remaining = self.playback_failures_remaining.lock().expect("playback failures lock");
        if *failures_remaining > 0 {
            *failures_remaining -= 1;
            return Err(anyhow!("platform_playback_failed"));
        }
        Ok(())
    }

    fn clear_all(&mut self) -> Result<()> {
        Ok(())
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

struct ClearFailsMediaSink {
    calls: Arc<Mutex<Vec<&'static str>>>,
}

#[cfg(not(target_os = "windows"))]
impl MediaControlSink for ClearFailsMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn set_playback(&mut self, _playback: MediaPlayback) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("playback");
        Ok(())
    }

    fn set_metadata(&mut self, _metadata: MediaMetadata<'_>) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("metadata");
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("clear");
        Err(anyhow!("clear failed"))
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl MediaControlSink for ClearFailsMediaSink {
    fn set_capabilities(&mut self, _capabilities: SystemMediaCapabilities) -> Result<()> {
        Ok(())
    }

    fn replace_base_metadata(&mut self, _metadata: &DesktopMediaBaseMetadata) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("metadata");
        Ok(())
    }

    fn set_artwork(&mut self, _artwork: Option<&str>) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("artwork");
        Ok(())
    }

    fn set_playback(&mut self, _playback: DesktopMediaPlaybackFields) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("playback");
        Ok(())
    }

    fn clear_all(&mut self) -> Result<()> {
        self.calls.lock().expect("recording sink calls lock").push("clear");
        Err(anyhow!("platform_clear_failed"))
    }

    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
}

// T1: accepted cache -> production publisher -> recording platform sink;
// no native media service, filesystem or playback runtime is started.
#[test]
fn desktop_media_runtime_capabilities_update_independently_and_retry_after_failure() {
    use crate::ui::player_state_cache::PlayerStateCache;
    use bevy::prelude::World;
    use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};
    let sink = RecordingMediaSink::default();
    let capabilities = sink.capabilities.clone();
    let calls = sink.calls.clone();
    let fail_next = sink.fail_capabilities.clone();
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = DesktopMediaSnapshot {
        playback_source: None,
        title: "Song".into(),
        artist: "Artist".into(),
        album: None,
        duration_ms: Some(180_000),
        position_ms: Some(42_000),
        playback_state: Some(PlaybackState::Playing),
        progress_held: false,
        cover_url: None,
        zone_id: "room".into(),
        music_id: None,
        cover_hash: None,
    };
    runtime.publish_snapshot(&snapshot).unwrap();
    calls.lock().unwrap().clear();
    let local = crate::zone_test_support::target("room");
    let authority = |revision, target| ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(local.host_endpoint_id),
        control_authority_revision: revision,
        authority: ZoneControlAuthorityState::Frozen { last_target: target },
        summaries: Vec::new(),
    };
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&authority(1, Some(local.clone())));
    let mut world = World::new();
    world.insert_resource(cache);
    world.insert_non_send(runtime);
    super::super::sync_desktop_media_capabilities(&mut world);
    super::super::sync_desktop_media_capabilities(&mut world);
    let stop_only = SystemMediaCapabilities {
        stop: true,
        ..Default::default()
    };
    assert_eq!(*capabilities.lock().unwrap(), [stop_only]);

    // A failed partial native write must invalidate the success marker, even
    // if the next original projection event returns to the previous value.
    world
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&authority(2, None));
    fail_next.store(true, Ordering::SeqCst);
    super::super::sync_desktop_media_capabilities(&mut world);
    assert!(
        world
            .get_non_send::<DesktopMediaRuntime>()
            .unwrap()
            .applied_capabilities
            .is_none()
    );
    world
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&authority(3, Some(local.clone())));
    super::super::sync_desktop_media_capabilities(&mut world);
    assert_eq!(
        *capabilities.lock().unwrap(),
        [stop_only, SystemMediaCapabilities::default(), stop_only]
    );
    assert!(
        calls.lock().unwrap().is_empty(),
        "capability publication must not rewrite content or playback"
    );
}

#[test]
fn desktop_media_runtime_publishes_metadata_before_playback_progress() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = RecordingMediaSink {
        calls: Arc::clone(&calls),
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = DesktopMediaSnapshot {
        title: "Song".to_string(),
        artist: "Artist".to_string(),
        album: None,
        duration_ms: Some(180_000),
        position_ms: Some(42_000),
        playback_state: Some(PlaybackState::Playing),
        progress_held: false,
        cover_url: None,
        zone_id: "zone-a".to_string(),
        playback_source: None,
        music_id: None,
        cover_hash: None,
    };

    runtime.publish_snapshot(&snapshot).expect("publish snapshot");

    #[cfg(target_os = "windows")]
    assert_eq!(
        calls.lock().expect("recording sink calls lock").as_slice(),
        ["metadata", "playback", "artwork"]
    );
    #[cfg(not(target_os = "windows"))]
    assert_eq!(
        calls.lock().expect("recording sink calls lock").as_slice(),
        ["metadata", "playback"]
    );
}

#[test]
fn desktop_media_runtime_clear_failure_preserves_successful_applied_stages() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = ClearFailsMediaSink {
        calls: Arc::clone(&calls),
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = DesktopMediaSnapshot {
        title: "Song".to_string(),
        artist: "Artist".to_string(),
        album: None,
        duration_ms: Some(180_000),
        position_ms: Some(42_000),
        playback_state: Some(PlaybackState::Playing),
        progress_held: false,
        cover_url: None,
        zone_id: "zone-a".to_string(),
        playback_source: None,
        music_id: None,
        cover_hash: None,
    };

    runtime.publish_snapshot(&snapshot).expect("publish snapshot");
    #[cfg(target_os = "windows")]
    assert!(runtime.clear_at(Instant::now()).is_err());
    #[cfg(not(target_os = "windows"))]
    assert!(runtime.clear().is_err());
    runtime.publish_snapshot(&snapshot).expect("republish snapshot");

    #[cfg(target_os = "windows")]
    assert_eq!(
        calls.lock().expect("recording sink calls lock").as_slice(),
        ["metadata", "playback", "artwork", "clear"]
    );
    #[cfg(not(target_os = "windows"))]
    assert_eq!(
        calls.lock().expect("recording sink calls lock").as_slice(),
        ["metadata", "playback", "clear", "metadata", "playback"]
    );
}

#[test]
fn desktop_media_runtime_retries_playback_only_after_metadata_succeeds_and_playback_fails() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let playback_failures_remaining = Arc::new(Mutex::new(1));
    let sink = PlaybackFailsOnceMediaSink {
        calls: Arc::clone(&calls),
        playback_failures_remaining,
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = DesktopMediaSnapshot {
        title: "Song".to_string(),
        artist: "Artist".to_string(),
        album: None,
        duration_ms: Some(180_000),
        position_ms: Some(42_000),
        playback_state: Some(PlaybackState::Playing),
        progress_held: false,
        cover_url: None,
        zone_id: "zone-a".to_string(),
        playback_source: None,
        music_id: None,
        cover_hash: None,
    };

    #[cfg(target_os = "windows")]
    {
        let now = Instant::now();
        let active_key = desktop_media_runtime_test_desired(0, &snapshot);
        runtime
            .publish_desired_snapshot_at(&active_key, now)
            .expect("partial publication remains available");
        let token = runtime
            .take_retry_deadlines_to_schedule()
            .into_iter()
            .find(|token| token.stage == DesktopMediaRetryStage::Publish(DesktopMediaPublishStage::Playback))
            .expect("playback retry deadline");
        runtime.handle_retry_deadline_at(token, now + Duration::from_secs(1));
    }
    #[cfg(not(target_os = "windows"))]
    {
        let result = runtime.publish_snapshot(&snapshot);
        assert!(result.is_err());
        runtime.publish_snapshot(&snapshot).expect("retry publish snapshot");
    }

    #[cfg(target_os = "windows")]
    assert_eq!(
        calls.lock().expect("recording sink calls lock").as_slice(),
        ["metadata", "playback", "artwork", "playback"]
    );
    #[cfg(not(target_os = "windows"))]
    assert_eq!(
        calls.lock().expect("recording sink calls lock").as_slice(),
        ["metadata", "playback", "playback"]
    );
}

#[test]
fn desktop_media_runtime_skips_metadata_when_only_position_changes() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = RecordingMediaSink {
        calls: Arc::clone(&calls),
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = DesktopMediaSnapshot {
        title: "Song".to_string(),
        artist: "Artist".to_string(),
        album: None,
        duration_ms: Some(180_000),
        position_ms: Some(42_000),
        playback_state: Some(PlaybackState::Playing),
        progress_held: false,
        cover_url: None,
        zone_id: "zone-a".to_string(),
        playback_source: None,
        music_id: None,
        cover_hash: None,
    };
    let progress_snapshot = DesktopMediaSnapshot {
        position_ms: Some(43_000),
        ..snapshot.clone()
    };

    runtime.publish_snapshot(&snapshot).expect("publish initial snapshot");
    runtime
        .publish_snapshot(&progress_snapshot)
        .expect("publish progress snapshot");

    let held = DesktopMediaSnapshot {
        progress_held: true,
        ..progress_snapshot.clone()
    };
    runtime.publish_snapshot(&held).expect("publish held progress");
    assert_eq!(
        playback_from_snapshot(&held),
        MediaPlayback::Paused {
            progress: Some(MediaPosition(Duration::from_millis(43_000)))
        }
    );
    runtime
        .publish_snapshot(&progress_snapshot)
        .expect("publish advancing progress at same position");

    #[cfg(target_os = "windows")]
    assert_eq!(
        calls.lock().expect("recording sink calls lock").as_slice(),
        ["metadata", "playback", "artwork", "playback", "playback", "playback"]
    );
    #[cfg(not(target_os = "windows"))]
    assert_eq!(
        calls.lock().expect("recording sink calls lock").as_slice(),
        ["metadata", "playback", "playback", "playback", "playback"]
    );
}

#[test]
fn desktop_media_runtime_updates_only_artwork_when_cover_arrives() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = RecordingMediaSink {
        calls: Arc::clone(&calls),
        ..Default::default()
    };
    let mut runtime = DesktopMediaRuntime::ready(Box::new(sink));
    let snapshot = DesktopMediaSnapshot {
        title: "Song".to_string(),
        artist: "Artist".to_string(),
        album: None,
        duration_ms: Some(180_000),
        position_ms: Some(42_000),
        playback_state: Some(PlaybackState::Playing),
        progress_held: false,
        cover_url: None,
        zone_id: "zone-a".to_string(),
        playback_source: None,
        music_id: None,
        cover_hash: Some("cover-hash".to_string()),
    };
    let cover_snapshot = DesktopMediaSnapshot {
        cover_url: Some("file:///tmp/cover.jpg".to_string()),
        ..snapshot.clone()
    };

    runtime.publish_snapshot(&snapshot).expect("publish initial snapshot");
    runtime
        .publish_snapshot(&cover_snapshot)
        .expect("publish cover snapshot");

    #[cfg(target_os = "windows")]
    assert_eq!(
        calls.lock().expect("recording sink calls lock").as_slice(),
        ["metadata", "playback", "artwork", "artwork"]
    );
    #[cfg(not(target_os = "windows"))]
    assert_eq!(
        calls.lock().expect("recording sink calls lock").as_slice(),
        ["metadata", "playback", "metadata", "playback"]
    );
}

#[test]
fn desktop_media_runtime_maps_set_position_to_absolute_seek() {
    let event = MediaControlEvent::SetPosition(MediaPosition(Duration::from_secs(42)));

    assert_eq!(
        map_media_control_event(event, Some(Duration::from_secs(5))),
        EventMapping::Dispatch(SystemMediaCommand::SeekTo { position_ms: 42_000 })
    );
}

#[test]
fn desktop_media_runtime_maps_relative_seek_to_fixed_step_when_platform_omits_duration() {
    assert_eq!(
        map_media_control_event(
            MediaControlEvent::Seek(SeekDirection::Forward),
            Some(Duration::from_secs(5))
        ),
        EventMapping::Dispatch(SystemMediaCommand::SeekBy { delta_ms: 10_000 })
    );
    assert_eq!(
        map_media_control_event(
            MediaControlEvent::Seek(SeekDirection::Backward),
            Some(Duration::from_secs(5))
        ),
        EventMapping::Dispatch(SystemMediaCommand::SeekBy { delta_ms: -10_000 })
    );
}

#[test]
fn desktop_media_runtime_ignores_unsupported_events_without_dispatching() {
    assert_eq!(
        map_media_control_event(MediaControlEvent::Raise, Some(Duration::from_secs(5))),
        EventMapping::Ignored
    );
}

#[test]
fn desktop_media_runtime_maps_buffering_to_paused_progress() {
    let snapshot = DesktopMediaSnapshot {
        title: "Song".to_string(),
        artist: "Artist".to_string(),
        album: None,
        duration_ms: Some(180_000),
        position_ms: Some(42_000),
        playback_state: Some(PlaybackState::Buffering),
        progress_held: false,
        cover_url: None,
        zone_id: "zone-a".to_string(),
        playback_source: None,
        music_id: None,
        cover_hash: None,
    };

    assert_eq!(
        playback_from_snapshot(&snapshot),
        MediaPlayback::Paused {
            progress: Some(MediaPosition(Duration::from_millis(42_000))),
        }
    );
}

#[test]
fn desktop_media_runtime_failed_selection_keeps_target_for_retry() {
    use lianyin_share::structs::player_state::PlaybackSelectionProjection;

    let mut state = PlayerState::new()
        .with_zone_id("zone-a".to_string())
        .with_playback_state(PlaybackState::Error);
    state.title = Some("New selection".to_string());
    state.selection = Some(PlaybackSelectionProjection {
        request_id: 7,
        can_navigate: true,
        phase: lianyin_share::structs::player_state::PlaybackSelectionPhase::SettledUncommitted,
    });
    let playback = DesktopMediaPlayback::from_player_state(&state).expect("failed target remains controllable");
    assert_eq!(playback.title.as_deref(), Some("New selection"));
    assert_eq!(
        media_playback_from_fields(&DesktopMediaPlaybackFields {
            playback_state: PlaybackState::Error,
            progress_held: false,
            position_ms: None,
        }),
        MediaPlayback::Paused { progress: None }
    );
    state.selection = None;
    assert!(DesktopMediaPlayback::from_player_state(&state).is_none());
}

#[test]
fn desktop_media_runtime_forwards_callback_events_through_bridge_channel() {
    let (tx, mut rx) = unbounded_channel();
    let bridge = DesktopMediaEventBridge::new(tx, None);

    bridge.handle(MediaControlEvent::Play);

    assert!(matches!(
        rx.try_recv().unwrap(),
        DesktopMediaRawEvent::Platform(MediaControlEvent::Play)
    ));
}

#[test]
fn desktop_media_runtime_requests_wake_after_platform_event_enqueue() {
    let (tx, mut rx) = unbounded_channel();
    let (bus, calls) = counting_wake_bus();
    let bridge = DesktopMediaEventBridge::new(tx, Some(bus.handle()));

    bridge.handle(MediaControlEvent::Play);

    assert!(matches!(
        rx.try_recv().unwrap(),
        DesktopMediaRawEvent::Platform(MediaControlEvent::Play)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(bus.snapshot().last_sources, vec![DesktopWakeSource::DesktopMediaEvent]);
}

#[cfg(target_os = "windows")]
// JUSTIFY(default/T0): callback capture uses only an in-memory channel and recoverable lock.
#[test]
fn system_media_command_envelope_guarded_callback_requires_and_captures_session_token() {
    let (tx, mut rx) = unbounded_channel();
    let tokens = DesktopMediaAcceptedTokenStore::default();
    let bridge =
        DesktopMediaEventBridge::new_with_dispatch_mode(tx, None, DesktopMediaDispatchMode::Guarded, tokens.clone());

    bridge.handle(MediaControlEvent::Play);
    assert!(rx.try_recv().is_err());

    let desired = desktop_media_runtime_test_desired(
        1,
        &DesktopMediaSnapshot {
            title: "Song".to_string(),
            artist: "Artist".to_string(),
            album: None,
            duration_ms: Some(100_000),
            position_ms: Some(5_000),
            playback_state: Some(PlaybackState::Playing),
            progress_held: false,
            cover_url: None,
            zone_id: "zone-a".to_string(),
            playback_source: None,
            music_id: None,
            cover_hash: None,
        },
    );
    tokens.replace(Some(desired.session_key.clone()));
    bridge.handle(MediaControlEvent::Pause);
    let DesktopMediaRawEvent::Guarded(envelope) = rx.try_recv().unwrap() else {
        panic!("expected guarded envelope");
    };
    assert_eq!(envelope.session_key, desired.session_key);
    assert_eq!(envelope.command, SystemMediaCommand::Pause);
}

#[test]
fn desktop_media_runtime_waits_for_primary_window_handle_on_windows() {
    let runtime = DesktopMediaRuntime::pending_window_handle();

    assert_eq!(runtime.state(), DesktopMediaControlState::PendingWindowHandle);
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_falls_back_to_window_entity_when_primary_marker_is_missing() {
    let mut world = World::new();
    let fallback = world.spawn(Window::default()).id();

    assert_eq!(primary_or_fallback_window_entity(&mut world), Some(fallback));
}

#[cfg(target_os = "windows")]
#[test]
fn desktop_media_runtime_prefers_primary_window_entity() {
    let mut world = World::new();
    let fallback = world.spawn(Window::default()).id();
    let primary = world.spawn((Window::default(), PrimaryWindow)).id();

    assert_eq!(primary_or_fallback_window_entity(&mut world), Some(primary));
    assert_ne!(primary_or_fallback_window_entity(&mut world), Some(fallback));
}

#[test]
fn desktop_media_runtime_keeps_session_alive_when_window_is_hidden_to_tray() {
    let mut runtime = DesktopMediaRuntime::ready(fake_media_sink());

    runtime.on_window_hidden_to_tray();

    assert_eq!(runtime.state(), DesktopMediaControlState::Ready);
    assert_eq!(runtime.session_count(), 1);
}

#[test]
fn desktop_media_runtime_transitions_to_disabled_after_init_error() {
    let runtime = DesktopMediaRuntime::from_init_result(Err(anyhow!("boom")));

    assert_eq!(runtime.state(), DesktopMediaControlState::Disabled);
}

#[cfg(not(target_os = "windows"))]
#[test]
fn audio_resource_desktop_input_identity_and_metadata_follow_source() {
    use crate::plugin::desktop_media::session::{DesktopMediaSessionModel, SessionUpdate};
    use lianyin_share::structs::player_state::{PlaybackBackgroundIdentity, PlaybackSourceProjection};
    let mut model = DesktopMediaSessionModel::default();
    let mut input = PlayerState::new()
        .with_title("Independent file".into())
        .with_playback_state(PlaybackState::Playing);
    input.playback_source = Some(PlaybackSourceProjection {
        background: PlaybackBackgroundIdentity::Input {
            id: uuid::Uuid::from_u128(1),
        },
        can_seek: true,
        live_program: None,
    });
    let SessionUpdate::Publish(snapshot) = model.apply_player_state(DesktopMediaPlayback::from_player_state(&input))
    else {
        panic!("input publishes without MusicId");
    };
    assert_eq!(snapshot.title, "Independent file");
    assert_eq!(snapshot.artist, "");
    assert!(snapshot.music_id.is_none());
    assert!(snapshot.cover_url.is_none());
    let old_key = model.active_key().clone();
    input.playback_source.as_mut().unwrap().background = PlaybackBackgroundIdentity::Input {
        id: uuid::Uuid::from_u128(2),
    };
    model.apply_player_state(DesktopMediaPlayback::from_player_state(&input));
    assert_ne!(model.active_key(), &old_key);
    assert_eq!(
        model.apply_cover_downloaded(old_key, "file:///old-cover".into()),
        SessionUpdate::Noop
    );
}

#[cfg(not(target_os = "windows"))]
#[test]
fn live_program_updates_desktop_media_on_one_session() {
    use crate::plugin::desktop_media::session::{DesktopMediaSessionModel, SessionUpdate};
    use lianyin_share::structs::player_state::{LiveProgram, PlaybackBackgroundIdentity, PlaybackSourceProjection};

    let mut model = DesktopMediaSessionModel::default();
    let mut state = PlayerState::new()
        .with_title("Fixture FM".into())
        .with_playback_state(PlaybackState::Playing);
    state.playback_source = Some(PlaybackSourceProjection {
        background: PlaybackBackgroundIdentity::Input {
            id: uuid::Uuid::from_u128(17),
        },
        can_seek: false,
        live_program: None,
    });
    model.apply_player_state(DesktopMediaPlayback::from_player_state(&state));
    let key = model.active_key().clone();
    for (program, title, artist) in [
        (
            Some(LiveProgram {
                track_id: None,
                title: "Artist A - Track A".into(),
                artist: None,
            }),
            "Artist A - Track A",
            "Fixture FM",
        ),
        (
            Some(LiveProgram {
                track_id: None,
                title: "Show B".into(),
                artist: None,
            }),
            "Show B",
            "Fixture FM",
        ),
        (None, "Fixture FM", ""),
    ] {
        state.playback_source.as_mut().unwrap().live_program = program;
        let SessionUpdate::Publish(snapshot) =
            model.apply_player_state(DesktopMediaPlayback::from_player_state(&state))
        else {
            panic!("programme change should publish metadata");
        };
        assert_eq!((snapshot.title.as_str(), snapshot.artist.as_str()), (title, artist));
        assert_eq!(model.active_key(), &key);
    }
}
