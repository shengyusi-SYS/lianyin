use super::{QualityEvent, record};
use crate::music_player::{
    types::{RendererOutputScope, StreamExecutionTuple},
    zone_audio_hub::PreciseSourceTerminalScope,
};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

pub(crate) use lianyin_playback_audio::pcm_processing::LimiterSignal;

#[derive(Debug, Clone)]
pub(crate) enum MixSite {
    Producer(PreciseSourceTerminalScope),
    Output {
        binding: RendererOutputScope,
        stream: StreamExecutionTuple,
    },
}

enum Owner {
    Producer(Arc<OnceLock<PreciseSourceTerminalScope>>),
    Output(MixSite),
}

pub(crate) struct MixReporter {
    owner: Owner,
    pub(crate) signal: Arc<LimiterSignal>,
    last_report: Option<Instant>,
    last_count: u64,
}

impl MixReporter {
    pub(crate) fn producer(scope: Arc<OnceLock<PreciseSourceTerminalScope>>) -> Self {
        Self::new(Owner::Producer(scope))
    }

    pub(crate) fn output(binding: RendererOutputScope, stream: StreamExecutionTuple) -> Self {
        Self::new(Owner::Output(MixSite::Output { binding, stream }))
    }

    fn new(owner: Owner) -> Self {
        Self {
            owner,
            signal: Arc::default(),
            last_report: None,
            last_count: 0,
        }
    }

    pub(crate) fn report(&mut self, ended: bool) {
        let (processed, attenuated) = self.signal.totals();
        if processed == 0
            || (!ended
                && (processed == self.last_count
                    || self.last_report.is_some_and(|at| at.elapsed() < Duration::from_secs(1))))
        {
            return;
        }
        let site = match &self.owner {
            Owner::Producer(scope) => match scope.get() {
                Some(scope) => MixSite::Producer(*scope),
                None => return,
            },
            Owner::Output(site) => site.clone(),
        };
        self.last_report = Some(Instant::now());
        self.last_count = processed;
        record(
            QualityEvent::Mix {
                site,
                processed_samples: processed,
                attenuated_samples: attenuated,
                ended,
            },
            ended,
        );
    }
}

impl Drop for MixReporter {
    fn drop(&mut self) {
        self.report(true);
    }
}
