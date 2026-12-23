use lianyin_backend::sync_gate0_probe::{ProbeBlockedReason, run_desktop_probe, run_desktop_probe_host, valid_run_id};
use std::path::PathBuf;

#[derive(Clone, Copy)]
enum Mode {
    DesktopHost,
    DesktopWorker,
}

fn main() {
    if let Err(reason) = run() {
        eprintln!("Gate0 probe BLOCKED: {reason}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), ProbeBlockedReason> {
    let mut args = std::env::args().skip(1);
    let mode = match args.next().as_deref() {
        Some("desktop") => Mode::DesktopHost,
        Some("desktop-worker") => Mode::DesktopWorker,
        _ => {
            return Err(ProbeBlockedReason::InvalidConfiguration(
                "first argument must select a supported probe mode".to_owned(),
            ));
        }
    };
    let run_id = args
        .next()
        .ok_or_else(|| ProbeBlockedReason::InvalidConfiguration("missing opaque run ID".to_owned()))?;
    if !valid_run_id(&run_id) {
        return Err(ProbeBlockedReason::InvalidConfiguration(
            "invalid opaque run ID".to_owned(),
        ));
    }
    let evidence_path = PathBuf::from(
        args.next()
            .ok_or_else(|| ProbeBlockedReason::InvalidConfiguration("missing evidence path".to_owned()))?,
    );
    if args.next().is_some() {
        return Err(ProbeBlockedReason::InvalidConfiguration(
            "unexpected arguments".to_owned(),
        ));
    }
    let device_id = std::env::var("LIANYIN_GATE0_DEVICE_ID").unwrap_or_default();
    match mode {
        Mode::DesktopHost => run_desktop_probe_host(&device_id, &run_id, &evidence_path),
        Mode::DesktopWorker => run_desktop_probe(&device_id, &run_id, &evidence_path),
    }
}
