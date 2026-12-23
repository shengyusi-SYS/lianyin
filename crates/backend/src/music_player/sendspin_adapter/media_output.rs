//! Cross the device callback boundary without locking or allocating there.
//! One log belongs to one renderer. Its owner supplies the execution scope.
use std::sync::Arc;

use crossbeam_queue::ArrayQueue;
use lianyin_share::structs::request::RenderedMediaSpan;
use parking_lot::Mutex;
use sendspin::audio::MediaOutputCallback;

#[derive(Debug)]
pub(crate) struct MediaOutputLog {
    pending: Arc<ArrayQueue<RenderedMediaSpan>>,
    recent: Mutex<Vec<RenderedMediaSpan>>,
}

impl MediaOutputLog {
    pub(crate) fn new() -> Self {
        Self {
            pending: Arc::new(ArrayQueue::new(512)),
            recent: Mutex::default(),
        }
    }

    pub(crate) fn callback(&self) -> MediaOutputCallback {
        let pending = self.pending.clone();
        Box::new(move |span| {
            pending.force_push(RenderedMediaSpan {
                start_us: span.start_us,
                end_us: span.end_us,
            });
        })
    }

    /// Keep a small tail for a lost renewal and for release before the next one.
    /// A discontinuity must never be reported as consumed media.
    pub(crate) fn snapshot(&self) -> Vec<RenderedMediaSpan> {
        const HISTORY: usize = 32;
        let mut recent = self.recent.lock();
        while let Some(span) = self.pending.pop() {
            if let Some(last) = recent.last_mut()
                && span.start_us >= last.start_us
                && span.start_us <= last.end_us
            {
                last.end_us = last.end_us.max(span.end_us);
            } else {
                recent.push(span);
            }
        }
        let expired = recent.len().saturating_sub(HISTORY);
        recent.drain(..expired);
        recent.clone()
    }
}
