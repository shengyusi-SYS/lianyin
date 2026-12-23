//! Display only observed values. A floating-point stream says nothing about
//! the original file's bit depth, system mixer or physical converter.
use crate::i18n::I18n;
use lianyin_share::structs::{
    player_state::{AudioPath, AudioPathSource, ZoneTransportPreference},
    request::OutputDeviceFormat,
};

fn khz(hz: u32) -> String {
    format!("{} kHz", f64::from(hz) / 1000.0)
}

fn lossy(codec: &str) -> bool {
    matches!(codec, "MP3" | "MP2" | "MP1" | "AAC" | "VORBIS" | "OPUS")
}

pub(super) fn source(source: Option<&AudioPathSource>, compact: bool, i18n: &I18n) -> String {
    let Some(source) = source else { return String::new() };
    let codec = source.codec.as_deref().unwrap_or_default().to_ascii_uppercase();
    let compressed = lossy(&codec);
    let mut parts = Vec::new();
    if !codec.is_empty() {
        parts.push(codec);
    }
    if !compressed && let Some(bits) = source.bits_per_sample {
        parts.push(format!("{bits} bit"));
    }
    if source.rate_hz > 0 {
        parts.push(khz(source.rate_hz));
    }
    if compressed && !compact {
        parts.push(i18n.t("audio-path-lossy"));
    }
    parts.join(" · ")
}

fn resample(from: Option<u32>, to: u32, i18n: &I18n) -> String {
    let label = i18n.t("audio-path-resample");
    match from {
        Some(rate) if rate != to => format!("{label} {} → {}", f64::from(rate) / 1000.0, khz(to)),
        _ => label,
    }
}

pub(super) fn transport(path: &AudioPath, i18n: &I18n) -> String {
    let mut parts = match path.supply {
        ZoneTransportPreference::Raw => return i18n.t("audio-path-raw"),
        ZoneTransportPreference::Pcm => vec!["PCM".to_owned(), i18n.t("audio-path-f32")],
        ZoneTransportPreference::Opus => vec!["Opus".to_owned()],
    };
    if let Some(rate) = path.rate_hz {
        parts.push(khz(rate));
    }
    if path.supply == ZoneTransportPreference::Opus {
        parts.push(i18n.t("audio-path-transcode"));
    }
    let mut lines = vec![parts.join(" · ")];
    if let Some(source) = &path.source {
        if let Some(rate) = path.rate_hz.filter(|rate| *rate != source.rate_hz) {
            lines.push(resample(Some(source.rate_hz), rate, i18n));
        }
        if path
            .channels
            .is_some_and(|channels| channels != u16::from(source.channels))
        {
            lines.push(i18n.t("audio-path-channels"));
        }
    }
    lines.join("\n")
}

fn sample_format(format: &str, i18n: &I18n) -> String {
    match format {
        "f32" => i18n.t("audio-path-f32"),
        "f64" => i18n.t("audio-path-f64"),
        _ => match format.strip_prefix(['i', 'u']).and_then(|bits| bits.parse::<u8>().ok()) {
            Some(bits) => format!("{bits} bit"),
            None => format.to_owned(),
        },
    }
}

pub(super) fn output(path: &AudioPath, format: Option<&OutputDeviceFormat>, raw: bool, i18n: &I18n) -> String {
    let mut lines = Vec::new();
    if raw {
        let mut operation = i18n.t("audio-path-decode");
        if path.mixing {
            operation.push_str(" · ");
            operation.push_str(&i18n.t("audio-path-mixing"));
        }
        lines.push(operation);
    }
    if let Some(format) = format {
        if format.resampled {
            lines.push(resample(
                path.rate_hz.or_else(|| path.source.as_ref().map(|s| s.rate_hz)),
                format.rate_hz,
                i18n,
            ));
        }
        if format.channel_conversion {
            lines.push(i18n.t("audio-path-channels"));
        }
        lines.push(format!(
            "{} · {}",
            sample_format(&format.sample_format, i18n),
            khz(format.rate_hz)
        ));
    }
    lines.join("\n")
}
