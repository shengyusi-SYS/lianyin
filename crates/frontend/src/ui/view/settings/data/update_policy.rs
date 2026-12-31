use bevy::prelude::*;
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, SetCatalogUpdatePolicyInvoke},
    settings::CatalogUpdatePolicy,
};
use ui_widget::{SelectOption, SelectProps};

use crate::{i18n::I18n, ui::widget::setting_row::save_select_on_change};

#[derive(Component, Clone, Copy)]
pub(super) struct UpdatePolicySelect;

const POLICIES: [(CatalogUpdatePolicy, &str); 3] = [
    (
        CatalogUpdatePolicy::AcceptSource,
        "settings-catalog-update-accept-source",
    ),
    (CatalogUpdatePolicy::KeepLocal, "settings-catalog-update-keep-local"),
    (CatalogUpdatePolicy::Ask, "settings-catalog-update-ask"),
];

pub(super) fn value(policy: CatalogUpdatePolicy) -> &'static str {
    match policy {
        CatalogUpdatePolicy::AcceptSource => "accept_source",
        CatalogUpdatePolicy::KeepLocal => "keep_local",
        CatalogUpdatePolicy::Ask => "ask",
    }
}

pub(super) fn row(
    i18n: &I18n,
    chevron: bevy_resvg::prelude::UiSvg,
    confirmed: CatalogUpdatePolicy,
) -> impl Bundle + use<> {
    super::super::settings_row_with_real_select(
        i18n.t("settings-catalog-update-policy"),
        i18n.t("settings-catalog-update-policy-desc"),
        SelectProps {
            options: POLICIES
                .iter()
                .map(|(policy, label)| SelectOption::new(value(*policy), i18n.t(label)))
                .collect(),
            selected: Some(value(confirmed).into()),
            chevron: Some(chevron.0),
            ..default()
        },
        (
            UpdatePolicySelect,
            save_select_on_change(
                "settings-catalog-update-save-failed",
                |key| {
                    POLICIES
                        .into_iter()
                        .find_map(|(policy, _)| (value(policy) == key).then_some(policy))
                },
                |ivk, policy| async move {
                    ivk.set_catalog_update_policy(SetCatalogUpdatePolicyInvoke { policy })
                        .await
                        .map(value)
                },
            ),
        ),
        false,
    )
}
