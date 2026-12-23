use std::fmt::Write as _;

use crate::{LogLevel, LogSource};
use tracing_subscriber::EnvFilter;

// Preserve the existing INFO budget, including deliberately quiet dependencies.
const DEFAULT_LOG_FILTER: &str = "info,wgpu_hal::vulkan::instance=warn,lianyin_backend::music_player::http_range_reader=info,lianyin_backend::music_player::actors::device_manager::enumerate=info,lianyin_peer_transport::tcp_discovery=info,lianyin_backend::handler::network=info,symphonia_format_isomp4=off,bevy_ecs::hierarchy=error";
// Raise detail only on paths needed for startup, playback and networking.
// Keep packet-level mDNS transport detail and clock model samples opt-in.
const DIAGNOSTIC_TARGETS: &[&str] = &[
    "startup",
    "lianyin_frontend::lifecycle",
    "lianyin_frontend::ui::playback_projection",
    "lianyin_backend::lifecycle",
    "lianyin_backend::music_player",
    "lianyin_backend::resource_publication::publication",
    "lianyin_backend::music_player::http_range_reader",
    "lianyin_backend::endpoint_client",
    "lianyin_backend::endpoint_server",
    "lianyin_peer_transport::tcp_discovery",
    "lianyin_backend::handler::network",
    "lianyin_backend::handler::sharing",
    "lianyin_backend::request_handler::device",
    "lianyin::sync_diagnostics::output",
    "lianyin::sync_diagnostics::pipeline",
    "iroh::endpoint",
    "iroh_h3",
    "symphonia",
];

pub(crate) fn rules(level: LogLevel) -> String {
    match level {
        LogLevel::Info => normal_budget(),
        LogLevel::Debug | LogLevel::Trace => {
            let mut rules = normal_budget();
            for target in DIAGNOSTIC_TARGETS {
                let _ = write!(rules, ",{target}={level}");
            }
            // Playback trace uses the application's bounded summaries. Dependency
            // frame traces can be enabled explicitly through RUST_LOG.
            rules.push_str(",cpal=debug,sendspin=debug,symphonia_format_isomp4=warn");
            rules
        }
        _ => level.to_string(),
    }
}

fn normal_budget() -> String {
    if cfg!(all(target_os = "android", not(debug_assertions))) {
        format!("{DEFAULT_LOG_FILTER},winit::platform_impl::android=error")
    } else {
        DEFAULT_LOG_FILTER.into()
    }
}

pub(crate) struct InitialFilter {
    pub filter: EnvFilter,
    pub source: LogSource,
    pub level: Option<LogLevel>,
    pub invalid_environment: bool,
}

pub(crate) fn initial(environment: Option<&str>) -> InitialFilter {
    if let Some(environment) = environment {
        if let Ok(filter) = EnvFilter::try_new(environment) {
            return InitialFilter {
                filter,
                source: LogSource::Environment,
                level: None,
                invalid_environment: false,
            };
        }
    }
    InitialFilter {
        filter: EnvFilter::new(rules(LogLevel::Info)),
        source: LogSource::Default,
        level: Some(LogLevel::Info),
        invalid_environment: environment.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io,
        sync::{Arc, Mutex},
    };
    use tracing_subscriber::{fmt::MakeWriter, prelude::*};

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);
    impl io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for Buffer {
        type Writer = Self;
        fn make_writer(&'a self) -> Self {
            self.clone()
        }
    }

    #[test]
    fn process_logging_environment_precedes_default_and_invalid_rules_fall_back() {
        let custom = initial(Some("error,bevy_render=trace,lianyin::sync_diagnostics=debug"));
        assert_eq!(custom.source, LogSource::Environment);
        assert_eq!(custom.level, None);
        assert!(!custom.invalid_environment);
        for input in [None, Some("lianyin=not-a-level")] {
            let fallback = initial(input);
            assert_eq!(fallback.source, LogSource::Default);
            assert_eq!(fallback.level, Some(LogLevel::Info));
            assert_eq!(fallback.invalid_environment, input.is_some());
        }
    }

    // T1: real reload and fmt dispatch, no global subscriber or process environment.
    #[test]
    fn process_logging_reload_changes_app_and_dependency_levels() {
        let buffer = Buffer::default();
        let (filter, reload) = tracing_subscriber::reload::Layer::new(EnvFilter::new(rules(LogLevel::Info)));
        let subscriber = tracing_subscriber::registry().with(filter).with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(buffer.clone()),
        );
        let emit = || {
            tracing::debug!(target: "lianyin_backend::music_player::http_range_reader", "own-debug");
            tracing::trace!(target: "lianyin_frontend::lifecycle", "own-trace");
            tracing::debug!(target: "iroh::endpoint::connection", "dependency-debug");
            tracing::trace!(target: "iroh_h3_client", "dependency-trace");
            tracing::info!(target: "third_party", "dependency-info");
            tracing::info!(target: "wgpu_hal::vulkan::instance", "vulkan-info");
            tracing::debug!(target: "bevy_render", "render-debug");
            tracing::debug!(target: "lianyin_frontend::ui::widget::pooled_card_grid", "layout-debug");
            tracing::debug!(target: "swarm_discovery::receiver", "mdns-packet-debug");
            tracing::debug!(target: "lianyin::sync_diagnostics", "clock-sample-debug");
            tracing::debug!(target: "lianyin::sync_diagnostics::output", "audio-output-debug");
            tracing::trace!(target: "lianyin::sync_diagnostics::output", "audio-output-trace");
            tracing::trace!(target: "lianyin::sync_diagnostics::pipeline", "audio-pipeline-trace");
            tracing::debug!(target: "sendspin::audio", "sendspin-debug");
            tracing::trace!(target: "sendspin::audio", "sendspin-frame-trace");
            tracing::trace!(target: "cpal::host::aaudio", "cpal-frame-trace");
            tracing::info!(target: "lianyin::sync_diagnostics", "clock-summary-info");
            tracing::warn!(target: "third_party", "dependency-warn");
        };
        tracing::subscriber::with_default(subscriber, || {
            for (level, debug, trace, info, warn) in [
                (LogLevel::Info, false, false, true, true),
                (LogLevel::Debug, true, false, true, true),
                (LogLevel::Trace, true, true, true, true),
                (LogLevel::Warn, false, false, false, true),
                (LogLevel::Off, false, false, false, false),
            ] {
                reload.reload(EnvFilter::new(rules(level))).unwrap();
                buffer.0.lock().unwrap().clear();
                emit();
                let text = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
                assert_eq!(text.contains("own-debug"), debug, "{level}: {text}");
                assert_eq!(text.contains("own-trace"), trace, "{level}: {text}");
                assert_eq!(text.contains("dependency-info"), info, "{level}: {text}");
                assert_eq!(text.contains("dependency-warn"), warn, "{level}: {text}");
                assert_eq!(text.contains("dependency-debug"), debug, "{level}: {text}");
                assert_eq!(text.contains("dependency-trace"), trace, "{level}: {text}");
                assert_eq!(text.contains("clock-summary-info"), info, "{level}: {text}");
                assert_eq!(text.contains("audio-output-debug"), debug, "{level}: {text}");
                assert_eq!(text.contains("audio-output-trace"), trace, "{level}: {text}");
                assert_eq!(text.contains("audio-pipeline-trace"), trace, "{level}: {text}");
                assert_eq!(text.contains("sendspin-debug"), debug, "{level}: {text}");
                for detail in [
                    "vulkan-info",
                    "render-debug",
                    "layout-debug",
                    "mdns-packet-debug",
                    "clock-sample-debug",
                    "sendspin-frame-trace",
                    "cpal-frame-trace",
                ] {
                    assert!(!text.contains(detail), "{level} captured {detail}: {text}");
                }
            }
        });
    }
}
