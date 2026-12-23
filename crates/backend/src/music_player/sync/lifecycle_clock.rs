use std::future::Future;
use std::pin::Pin;
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct PreciseLifecycleInstant(u64);

impl PreciseLifecycleInstant {
    pub fn from_millis(value: u64) -> Self {
        Self(value)
    }

    pub fn as_millis(self) -> u64 {
        self.0
    }

    pub fn saturating_add(self, duration: Duration) -> Self {
        let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        Self(self.0.saturating_add(millis))
    }
}

impl From<u64> for PreciseLifecycleInstant {
    fn from(value: u64) -> Self {
        Self::from_millis(value)
    }
}

pub trait PreciseLifecycleClock: Send + Sync + 'static {
    fn now(&self) -> PreciseLifecycleInstant;

    fn wait_until(&self, deadline: PreciseLifecycleInstant) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

#[derive(Debug)]
pub struct TokioPreciseLifecycleClock {
    origin: std::time::Instant,
}

impl TokioPreciseLifecycleClock {
    pub fn new() -> Self {
        Self {
            origin: std::time::Instant::now(),
        }
    }
}

impl Default for TokioPreciseLifecycleClock {
    fn default() -> Self {
        Self::new()
    }
}

impl PreciseLifecycleClock for TokioPreciseLifecycleClock {
    fn now(&self) -> PreciseLifecycleInstant {
        PreciseLifecycleInstant::from_millis(u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX))
    }

    fn wait_until(&self, deadline: PreciseLifecycleInstant) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let remaining = deadline.as_millis().saturating_sub(self.now().as_millis());
            if remaining > 0 {
                tokio::time::sleep(Duration::from_millis(remaining)).await;
            }
        })
    }
}

#[cfg(test)]
#[derive(Debug, Default)]
pub struct ManualPreciseLifecycleClock {
    now_ms: AtomicU64,
    changed: tokio::sync::Notify,
}

#[cfg(test)]
impl ManualPreciseLifecycleClock {
    pub fn shared(start_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            now_ms: AtomicU64::new(start_ms),
            changed: tokio::sync::Notify::new(),
        })
    }

    pub fn advance_by(&self, duration: Duration) {
        let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        self.now_ms.fetch_add(millis, Ordering::AcqRel);
        self.changed.notify_waiters();
    }
}

#[cfg(test)]
impl PreciseLifecycleClock for ManualPreciseLifecycleClock {
    fn now(&self) -> PreciseLifecycleInstant {
        PreciseLifecycleInstant::from_millis(self.now_ms.load(Ordering::Acquire))
    }

    fn wait_until(&self, deadline: PreciseLifecycleInstant) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            while self.now() < deadline {
                let notified = self.changed.notified();
                if self.now() >= deadline {
                    break;
                }
                notified.await;
            }
        })
    }
}
