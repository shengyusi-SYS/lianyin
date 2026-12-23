//! 国际化资源。启动期同步构建，App 全生命周期不变。

use std::sync::Arc;

use bevy::prelude::*;
use fluent_bundle::concurrent::FluentBundle;
use fluent_bundle::{FluentArgs, FluentResource};
use fluent_syntax::ast::Pattern;
use tracing::{info, warn};
use unic_langid::LanguageIdentifier;

use lianyin_share::structs::settings::FrontendSettings;

// ---- 单一数据源 ----

/// FTL 文件清单：与 `lianyin-asset-manifest` 同源。
pub use lianyin_asset_manifest::{FALLBACK_LOCALE, ftl_files};

/// UI 展示用 locale 条目（code + 展示名）。
///
/// `code` 必须与 `lianyin_asset_manifest::LOCALES` 保持一致，
/// 由 `locale_codes_match_manifest` 单测锁定。
pub struct LocaleEntry {
    pub code: &'static str,
    pub display_name: &'static str,
}

pub const LOCALES: &[LocaleEntry] = &[
    LocaleEntry {
        code: "zh-CN",
        display_name: "简体中文",
    },
    LocaleEntry {
        code: "en",
        display_name: "English",
    },
];

// ---- locale 决议 ----

/// 将任意系统 locale 映射到支持的 code。
pub fn resolve_locale(system_locale: &str) -> &'static str {
    if system_locale.starts_with("zh") { "zh-CN" } else { "en" }
}

#[tracing::instrument(skip_all, fields(user = ?settings.locale))]
pub fn resolve_effective_locale(settings: &FrontendSettings) -> String {
    if let Some(user) = settings.locale.as_deref() {
        if LOCALES.iter().any(|e| e.code == user) {
            return user.to_string();
        }
        warn!(user, "unknown user locale, falling back to system detection");
    }
    let sys = sys_locale::get_locale().unwrap_or_default();
    resolve_locale(&sys).to_string()
}

// ---- Resource ----

#[derive(Resource, Clone)]
pub struct I18n {
    primary: Arc<FluentBundle<FluentResource>>,
    fallback: Arc<FluentBundle<FluentResource>>,
}

impl I18n {
    /// Locale currently rendered by this process (settings changes require restart).
    pub fn locale(&self) -> String {
        self.primary
            .locales
            .first()
            .map(ToString::to_string)
            .unwrap_or_else(|| FALLBACK_LOCALE.to_owned())
    }

    pub fn t(&self, key: &str) -> String {
        self.format(key, None)
    }

    pub fn t_args(&self, key: &str, args: &FluentArgs<'_>) -> String {
        self.format(key, Some(args))
    }

    fn format(&self, key: &str, args: Option<&FluentArgs<'_>>) -> String {
        if let Some(s) = Self::try_format(&self.primary, key, args) {
            return s;
        }
        if !Arc::ptr_eq(&self.primary, &self.fallback)
            && let Some(s) = Self::try_format(&self.fallback, key, args)
        {
            warn!(key, "i18n key missing in primary, used fallback");
            return s;
        }
        warn!(key, "i18n key missing in all locales");
        key.to_string()
    }

    fn try_format(bundle: &FluentBundle<FluentResource>, key: &str, args: Option<&FluentArgs<'_>>) -> Option<String> {
        let pattern: &Pattern<&str> = bundle.get_message(key)?.value()?;
        let mut errors = vec![];
        let result = bundle.format_pattern(pattern, args, &mut errors);
        if !errors.is_empty() {
            warn!(key, ?errors, "Fluent format errors");
        }
        Some(result.into_owned())
    }
}

// ---- 构建 ----

#[tracing::instrument(skip_all, fields(locale = %locale))]
pub fn build_i18n(locale: &str) -> I18n {
    let primary = Arc::new(build_bundle(locale));
    let fallback = if locale == FALLBACK_LOCALE {
        Arc::clone(&primary)
    } else {
        Arc::new(build_bundle(FALLBACK_LOCALE))
    };
    info!(primary = %locale, fallback = %FALLBACK_LOCALE, "i18n built");
    I18n { primary, fallback }
}

fn build_bundle(locale: &str) -> FluentBundle<FluentResource> {
    let langid: LanguageIdentifier = locale.parse().unwrap_or_else(|_| "en".parse().unwrap());
    let mut bundle = FluentBundle::new_concurrent(vec![langid]);
    // 禁用 BiDi Unicode 隔离字符（否则插值会被 \u{2068}..\u{2069} 包裹，影响拼接）
    bundle.set_use_isolating(false);

    for file in ftl_files() {
        let src_opt = load_ftl_source(locale, file);
        // 默认 locale 的 common.ftl 额外启用 embedded fallback（覆盖整个 assets/locales 缺失的极端场景）。
        let src_opt = if src_opt.is_none() && locale == FALLBACK_LOCALE && file == "common.ftl" {
            crate::runtime_assets::embedded_en_common().map(|s| s.to_string())
        } else {
            src_opt
        };
        match src_opt {
            Some(src) => match FluentResource::try_new(src) {
                Ok(res) => {
                    if let Err(errs) = bundle.add_resource(res) {
                        warn!(locale, file, ?errs, "fluent add_resource errors");
                    }
                }
                Err((res, errs)) => {
                    warn!(locale, file, ?errs, "fluent parse errors (partial)");
                    let _ = bundle.add_resource(res);
                }
            },
            None => warn!(locale, file, "ftl source missing, skipped"),
        }
    }
    bundle
}

fn load_ftl_source(locale: &str, file: &str) -> Option<String> {
    let rel = format!("locales/{}/{}", locale, file);
    crate::runtime_assets::read_text(&rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forbidden_phrases_zh() -> [String; 3] {
        [
            "授予".to_string() + "我的",
            "授权".to_string() + "我",
            "对方".to_string() + "授权" + "我",
        ]
    }

    fn forbidden_phrases_en() -> [String; 2] {
        ["grant".to_string() + "ed to me", "grant".to_string() + "ed by"]
    }

    #[test]
    fn resolve_locale_maps_zh_variants_to_zhcn() {
        assert_eq!(resolve_locale("zh-CN"), "zh-CN");
        assert_eq!(resolve_locale("zh-TW"), "zh-CN");
        assert_eq!(resolve_locale("zh"), "zh-CN");
    }

    #[test]
    fn resolve_locale_defaults_to_en() {
        assert_eq!(resolve_locale("en-US"), "en");
        assert_eq!(resolve_locale("fr-FR"), "en");
        assert_eq!(resolve_locale(""), "en");
    }

    #[test]
    fn all_existing_ftl_files_parse() {
        // 跳过缺失文件（仍在迁移中），仅校验已存在的 FTL 可被 Fluent 解析
        for entry in LOCALES {
            for file in ftl_files() {
                if let Some(src) = load_ftl_source(entry.code, file) {
                    FluentResource::try_new(src)
                        .unwrap_or_else(|(_, e)| panic!("parse errors in {}/{}: {:?}", entry.code, file, e));
                }
            }
        }
    }

    #[test]
    fn key_sets_match_across_locales() {
        use std::collections::BTreeSet;
        let mut per_locale: Vec<(&str, BTreeSet<String>)> = vec![];
        for entry in LOCALES {
            let mut keys = BTreeSet::new();
            for file in ftl_files() {
                let Some(src) = load_ftl_source(entry.code, file) else {
                    continue;
                };
                let res = FluentResource::try_new(src).unwrap();
                for entry_ast in res.entries() {
                    if let fluent_syntax::ast::Entry::Message(m) = entry_ast {
                        keys.insert(m.id.name.to_string());
                    }
                }
            }
            per_locale.push((entry.code, keys));
        }
        let (_, base_keys) = &per_locale[0];
        for (code, keys) in &per_locale[1..] {
            let missing: Vec<_> = base_keys.difference(keys).collect();
            let extra: Vec<_> = keys.difference(base_keys).collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "{} key mismatch: missing={:?} extra={:?}",
                code,
                missing,
                extra
            );
        }
    }

    #[test]
    fn t_falls_back_to_en_then_key() {
        let i18n = build_i18n("zh-CN");
        // 已知存在的 key
        assert_eq!(i18n.t("confirm"), "确认");
        // 完全不存在的 key：回落到 key 本身
        assert_eq!(i18n.t("__nonexistent_key__"), "__nonexistent_key__");
    }

    #[test]
    fn accessible_remove_copy_describes_request_not_completed_revocation_in_zh() {
        let i18n = build_i18n("zh-CN");
        let label = i18n.t("settings-network-accessible-remove-label");
        let detail = i18n.t("settings-network-accessible-remove-detail");
        let mut args = FluentArgs::new();
        args.set("name", "Peer A");
        let confirm_body = i18n.t_args("settings-network-accessible-remove-confirm-body", &args);
        let granted_title = i18n.t("settings-network-granted-title");

        assert_eq!(label, "移除");
        assert!(detail.contains("停止在本机使用此访问"));
        assert!(detail.contains("请求撤回这份访问"));
        assert!(confirm_body.contains("停止在本机使用“Peer A”的访问"));
        assert!(confirm_body.contains("请求撤回这份访问"));
        assert!(!confirm_body.contains("已撤回"));
        assert_eq!(granted_title, "我已授权的权限");
        for phrase in forbidden_phrases_zh() {
            assert!(!detail.contains(&phrase));
            assert!(!confirm_body.contains(&phrase));
            assert!(!granted_title.contains(&phrase));
        }
    }

    #[test]
    fn accessible_remove_copy_describes_request_not_completed_revocation_in_en() {
        let i18n = build_i18n("en");
        let label = i18n.t("settings-network-accessible-remove-label");
        let detail = i18n.t("settings-network-accessible-remove-detail");
        let mut args = FluentArgs::new();
        args.set("name", "Peer A");
        let confirm_body = i18n.t_args("settings-network-accessible-remove-confirm-body", &args);
        let granted_title = i18n.t("settings-network-granted-title");
        let label = label.to_lowercase();
        let detail = detail.to_lowercase();
        let confirm_body = confirm_body.to_lowercase();
        let granted_title = granted_title.to_lowercase();

        assert_eq!(label, "remove");
        assert!(detail.contains("stop using this access on this device"));
        assert!(detail.contains("request that the access be revoked"));
        assert!(confirm_body.contains("stop using access to “peer a” on this device"));
        assert!(confirm_body.contains("request that the access be revoked"));
        assert!(!confirm_body.contains("already revoked"));
        assert_eq!(granted_title, "permissions i granted");
        for phrase in forbidden_phrases_en() {
            assert!(!detail.contains(&phrase));
            assert!(!confirm_body.contains(&phrase));
            assert!(!granted_title.contains(&phrase));
        }
    }

    #[test]
    fn locale_codes_match_manifest() {
        let frontend: Vec<&str> = LOCALES.iter().map(|e| e.code).collect();
        let manifest: Vec<&str> = lianyin_asset_manifest::LOCALES.to_vec();
        assert_eq!(frontend, manifest);
    }

    #[test]
    fn embedded_en_common_parses_as_fluent() {
        let src = crate::runtime_assets::embedded_en_common().expect("embedded present by default");
        FluentResource::try_new(src.to_string()).expect("embedded common.ftl must parse");
    }
}
