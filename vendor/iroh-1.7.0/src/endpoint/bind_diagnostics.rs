//! Finite bind-stage timings, without endpoint IDs or network configuration.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

static NEXT_BIND: AtomicU64 = AtomicU64::new(1);

pub(crate) struct BindDiagnostics {
    run: u64,
    started: Instant,
    previous: Instant,
}

impl BindDiagnostics {
    pub(crate) fn new() -> Self {
        let started = Instant::now();
        Self {
            run: NEXT_BIND.fetch_add(1, Ordering::Relaxed),
            started,
            previous: started,
        }
    }

    pub(crate) fn stage(&mut self, stage: &'static str) {
        let now = Instant::now();
        tracing::info!(
            target: "iroh::endpoint::startup",
            event = "endpoint_bind_stage",
            bind_run = self.run,
            stage,
            stage_ms = now.duration_since(self.previous).as_millis() as u64,
            bind_elapsed_ms = now.duration_since(self.started).as_millis() as u64,
            "endpoint bind stage complete"
        );
        self.previous = now;
    }
}
