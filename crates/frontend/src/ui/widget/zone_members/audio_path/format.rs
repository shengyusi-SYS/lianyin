//! Display only observed values. A floating-point stream says nothing about
//! the original file's bit depth, system mixer or physical converter.
use crate::{i18n::I18n, ui::widget::statistics::format_dsd};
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
    if let Some(label) = format_dsd(&codec, source.rate_hz, compact) {
        return label;
    }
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

fn is_dsd(source: &AudioPathSource) -> bool {
    source
        .codec
        .as_deref()
        .is_some_and(|codec| codec.eq_ignore_ascii_case("dsd"))
}

/// Show one step only when DSD conversion directly feeds PCM transport.
pub(super) fn sends_converted_pcm(path: &AudioPath) -> bool {
    path.supply == ZoneTransportPreference::Pcm
        && !path.mixing
        && path.decoded_rate_hz.is_some()
        && path.decoded_rate_hz == path.rate_hz
        && path.source.as_ref().is_some_and(is_dsd)
}

/// The 1-bit input rate is never an output PCM clock. Opus has its own clock.
pub(super) fn conversion(path: &AudioPath) -> Option<String> {
    path.source.as_ref().filter(|source| is_dsd(source))?;
    Some(match path.decoded_rate_hz {
        Some(rate) => format!("PCM · {}", khz(rate)),
        None => "PCM".to_owned(),
    })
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
        let decoded = if is_dsd(source) {
            path.decoded_rate_hz
        } else {
            Some(source.rate_hz)
        };
        if let (Some(from), Some(to)) = (decoded, path.rate_hz)
            && from != to
        {
            lines.push(resample(Some(from), to, i18n));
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
        if let Some(pcm) = conversion(path) {
            operation.push_str(" → ");
            operation.push_str(&pcm);
        }
        if path.mixing {
            operation.push_str(" · ");
            operation.push_str(&i18n.t("audio-path-mixing"));
        }
        lines.push(operation);
    }
    if let Some(format) = format {
        if format.resampled {
            lines.push(resample(
                path.rate_hz
                    .or(path.decoded_rate_hz)
                    .or_else(|| path.source.as_ref().filter(|s| !is_dsd(s)).map(|s| s.rate_hz)),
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

#[cfg(test)]
#[test]
fn audio_path_keeps_dsd_conversion_separate_from_opus_and_device_clocks() {
    let i18n = crate::i18n::build_i18n("zh-CN");
    let mut path = AudioPath {
        execution_id: uuid::Uuid::nil(),
        source_id: uuid::Uuid::nil(),
        source: Some(AudioPathSource {
            codec: Some("dsd".into()),
            rate_hz: 5_644_800,
            channels: 2,
            bits_per_sample: Some(1),
        }),
        source_endpoint_id: None,
        decoded_rate_hz: Some(88_200),
        supply: ZoneTransportPreference::Opus,
        rate_hz: Some(48_000),
        channels: Some(2),
        mixing: false,
        outputs: vec![],
    };
    assert_eq!(conversion(&path).as_deref(), Some("PCM · 88.2 kHz"));
    assert!(transport(&path, &i18n).contains("88.2 → 48 kHz"));
    path.supply = ZoneTransportPreference::Pcm;
    path.rate_hz = Some(88_200);
    assert!(sends_converted_pcm(&path));
    path.supply = ZoneTransportPreference::Raw;
    assert_eq!(output(&path, None, true, &i18n), "原文件解码 → PCM · 88.2 kHz");
}
