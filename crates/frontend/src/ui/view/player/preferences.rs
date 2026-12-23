//! Appearance persistence. Live slider preview stays local; final input
//! coalesces into the existing settings Invoke/atomic-write path.
use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, SetAppearancePreferencesInvoke},
    settings::{FrontendSettings, LyricFont, PlayerPreferences, ShellGlassSettings},
};

use crate::{plugin::AsyncTask, ui::ui_event::WarningEvent};

#[derive(Resource, Clone)]
pub(crate) struct Preferences {
    pub value: PlayerPreferences,
    pub lyric_font: LyricFont,
    pub shell_glass: ShellGlassSettings,
    confirmed: SetAppearancePreferencesInvoke,
    pending: Option<SetAppearancePreferencesInvoke>,
    in_flight: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self::from_settings(&FrontendSettings::default())
    }
}

impl Preferences {
    pub(crate) fn from_settings(settings: &FrontendSettings) -> Self {
        let confirmed = SetAppearancePreferencesInvoke {
            player: settings.player,
            lyric_font: settings.lyric_font.clone(),
            shell_glass: settings.shell_glass,
        }
        .normalized();
        Self {
            value: confirmed.player,
            lyric_font: confirmed.lyric_font.clone(),
            shell_glass: confirmed.shell_glass,
            confirmed,
            pending: None,
            in_flight: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn new(player: PlayerPreferences) -> Self {
        Self::from_settings(&FrontendSettings {
            player,
            ..Default::default()
        })
    }

    fn snapshot(&self) -> SetAppearancePreferencesInvoke {
        SetAppearancePreferencesInvoke {
            player: self.value,
            lyric_font: self.lyric_font.clone(),
            shell_glass: self.shell_glass,
        }
    }
}

/// Called for a completed gesture/selection, never for every drag sample.
pub(crate) fn save(world: &mut World) {
    let mut state = world.resource_mut::<Preferences>();
    state.pending = Some(state.snapshot().normalized());
    dispatch(world);
}

fn dispatch(world: &mut World) {
    let mut state = world.resource_mut::<Preferences>();
    if state.in_flight {
        return;
    }
    let Some(value) = state.pending.take() else { return };
    if value == state.confirmed {
        return;
    }
    state.in_flight = true;
    world.commands().trigger(AsyncTask::spawn(async move |sender| {
        let result = sender.set_appearance_preferences(value.clone()).await;
        let mut commands = CommandQueue::default();
        commands.push(move |world: &mut World| finish(world, value, result));
        Ok(commands)
    }));
}

fn finish(
    world: &mut World,
    sent: SetAppearancePreferencesInvoke,
    result: anyhow::Result<SetAppearancePreferencesInvoke>,
) {
    let failed = result.is_err();
    {
        let mut state = world.resource_mut::<Preferences>();
        state.in_flight = false;
        match result {
            Ok(saved) => state.confirmed = saved,
            Err(error) => {
                warn!(%error, "could not save appearance preferences");
                if state.pending.is_none() && state.snapshot() == sent {
                    state.value = state.confirmed.player;
                    state.lyric_font = state.confirmed.lyric_font.clone();
                    state.shell_glass = state.confirmed.shell_glass;
                }
            }
        }
    }
    if failed {
        world.trigger(WarningEvent {
            i18n_key: "settings-appearance-save-failed".into(),
            args: Default::default(),
        });
    }
    dispatch(world);
}
