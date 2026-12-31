use crate::{i18n::I18n, render_backend, ui::widget::setting_row::save_select_on_change};
use bevy::{prelude::*, ui::InteractionDisabled};
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, SetFrontendSettingsInvoke},
    settings::RenderBackend,
};
use ui_widget::{SelectOption, SelectProps};

use super::general::GeneralSelect;

pub(super) fn row(i18n: &I18n, chevron: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    let options = render_backend::choices()
        .map(|backend| {
            let value = render_backend::value(backend);
            let label = if backend == RenderBackend::Auto {
                i18n.t("settings-general-render-backend-auto")
            } else {
                value.to_string()
            };
            SelectOption::new(value, label)
        })
        .collect();
    super::settings_row_with_real_select(
        i18n.t("settings-general-render-backend"),
        i18n.t("settings-general-render-backend-desc"),
        SelectProps {
            options,
            chevron: Some(chevron.0),
            selected: None,
            placeholder: i18n.t("settings-general-render-backend-auto"),
            ..default()
        },
        (
            GeneralSelect::RenderBackend,
            InteractionDisabled,
            save_select_on_change(
                "settings-general-display-save-failed",
                |key| render_backend::choices().find(|&backend| render_backend::value(backend) == key),
                |ivk, preference| async move {
                    ivk.set_frontend_settings(SetFrontendSettingsInvoke::RenderBackend(preference))
                        .await?;
                    Ok(render_backend::value(preference))
                },
            ),
        ),
        false,
    )
}
