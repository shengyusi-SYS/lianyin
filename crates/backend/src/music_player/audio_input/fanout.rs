//! One bounded PCM ring. A pull source can run as fast as its fastest consumer.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tokio::sync::{Notify, broadcast, watch};

use super::buffered::{BUFFERED_BLOCKS, FeedMessage, InputCancellation, InputFeedError};

#[derive(Clone)]
struct Delivery {
    sequence: u64,
    message: FeedMessage,
}

#[derive(Default)]
struct Progress {
    sent: u64,
    read: u64,
    readers: usize,
}

pub(super) struct SourceRing {
    sender: broadcast::Sender<Delivery>,
    progress: Mutex<Progress>,
    space: Notify,
    clocked: bool,
    presenters: OnceLock<watch::Sender<usize>>,
}

impl SourceRing {
    pub(super) fn new(clocked: bool) -> Arc<Self> {
        Arc::new(Self {
            sender: broadcast::channel(BUFFERED_BLOCKS).0,
            progress: Mutex::default(),
            space: Notify::new(),
            clocked,
            presenters: OnceLock::new(),
        })
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub(super) fn has_readers(&self) -> bool {
        self.progress().readers != 0
    }

    pub(super) fn observe_presentation(&self) -> watch::Receiver<usize> {
        self.presenters.get_or_init(|| watch::channel(0).0).subscribe()
    }

    pub(super) fn presentation(&self) -> Option<SourcePresentation> {
        self.presenters
            .get()
            .cloned()
            .map(|count| SourcePresentation { count, active: false })
    }

    pub(super) fn subscribe(self: &Arc<Self>) -> SourceReader {
        let mut progress = self.progress();
        let receiver = self.sender.subscribe();
        progress.read = progress.sent;
        progress.readers += 1;
        self.space.notify_waiters();
        SourceReader {
            ring: self.clone(),
            receiver,
            presentation: None,
        }
    }

    pub(super) async fn publish(&self, message: FeedMessage, cancel: &InputCancellation) -> Result<(), InputFeedError> {
        loop {
            let space = self.space.notified();
            tokio::pin!(space);
            space.as_mut().enable();
            {
                let mut progress = self.progress();
                if cancel.is_cancelled() {
                    return Err(InputFeedError::Closed);
                }
                if progress.readers == 0 {
                    return Ok(());
                }
                if self.clocked || progress.sent - progress.read < BUFFERED_BLOCKS as u64 {
                    progress.sent += 1;
                    let _ = self.sender.send(Delivery {
                        sequence: progress.sent,
                        message,
                    });
                    return Ok(());
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(InputFeedError::Closed),
                _ = &mut space => {}
            }
        }
    }
}

pub(super) struct SourcePresentation {
    count: watch::Sender<usize>,
    active: bool,
}

impl SourcePresentation {
    pub(super) fn set(&mut self, active: bool) {
        if self.active != active {
            self.count
                .send_modify(|count| if active { *count += 1 } else { *count -= 1 });
            self.active = active;
        }
    }
}

impl Drop for SourcePresentation {
    fn drop(&mut self) {
        self.set(false);
    }
}

pub(super) struct SourceReader {
    ring: Arc<SourceRing>,
    receiver: broadcast::Receiver<Delivery>,
    presentation: Option<SourcePresentation>,
}

impl SourceReader {
    pub(super) fn set_presenting(&mut self, playing: bool) {
        if self.presentation.is_none() && playing {
            self.presentation = self.ring.presentation();
        }
        if let Some(presentation) = &mut self.presentation {
            presentation.set(playing);
        }
    }

    pub(super) fn len(&self) -> usize {
        self.receiver.len()
    }

    pub(super) fn join_current(&mut self) {
        let mut progress = self.ring.progress();
        self.receiver = self.receiver.resubscribe();
        progress.read = progress.sent;
        self.ring.space.notify_waiters();
    }

    fn read(&self, delivery: Delivery) -> FeedMessage {
        if !self.ring.clocked {
            let mut progress = self.ring.progress();
            if delivery.sequence > progress.read {
                progress.read = delivery.sequence;
                self.ring.space.notify_waiters();
            }
        }
        delivery.message
    }

    pub(super) fn try_recv(&mut self) -> Result<FeedMessage, broadcast::error::TryRecvError> {
        let delivery = self.receiver.try_recv()?;
        Ok(self.read(delivery))
    }

    pub(super) async fn recv(&mut self) -> Result<FeedMessage, broadcast::error::RecvError> {
        let delivery = self.receiver.recv().await?;
        Ok(self.read(delivery))
    }
}

impl Drop for SourceReader {
    fn drop(&mut self) {
        self.set_presenting(false);
        self.ring.progress().readers -= 1;
        self.ring.space.notify_waiters();
    }
}
