#[cfg(any(target_os = "android", target_os = "ios"))]
use bevy::{
    ecs::world::CommandQueue,
    window::{PrimaryWindow, RawHandleWrapper},
};
use bevy::{prelude::*, ui::InteractionDisabled, ui_widgets::Activate};
use tokio::sync::oneshot;
#[cfg(any(target_os = "android", target_os = "ios"))]
use ui_widget::TextInputContainer;
use ui_widget::{ShowToast, TextInputValue};

use crate::i18n::I18n;
#[cfg(any(target_os = "android", target_os = "ios"))]
use crate::plugin::AsyncTask;

#[cfg(any(target_os = "android", target_os = "ios"))]
use super::super::pairing_scan;
use super::super::pairing_scan::ScanOutcome;
#[cfg(any(target_os = "android", target_os = "ios"))]
use super::{DialogForm, FindDeviceSubmit};
use super::{FindDeviceDialog, PairingDraft};

#[derive(Component)]
pub(super) struct ScanLifetime {
    // Dropping the dialog cancels platform capture.
    _closed: oneshot::Sender<()>,
}

#[derive(Clone, Copy)]
struct ScanReceipt {
    root: Entity,
    input: Entity,
    scan_button: Entity,
    submit: Entity,
    generation: u64,
}

impl ScanReceipt {
    fn apply(self, world: &mut World, outcome: ScanOutcome) {
        if !world
            .get::<FindDeviceDialog>(self.root)
            .is_some_and(|dialog| !dialog.closed)
        {
            return;
        }
        let Some(mut draft) = world.get_mut::<PairingDraft>(self.root) else {
            return;
        };
        if !draft.is_current_scan(self.generation) {
            return;
        }
        let mut fill = None;
        let feedback = match outcome {
            ScanOutcome::Text(text) => {
                fill = draft.complete_scan(self.generation, &text);
                fill.is_none().then_some("pairing-scan-invalid")
            }
            ScanOutcome::Cancelled => None,
            ScanOutcome::PermissionDenied => Some("pairing-scan-permission"),
            ScanOutcome::Unavailable => Some("pairing-scan-unavailable"),
        };
        draft.end_scan(self.generation);
        world.entity_mut(self.root).remove::<ScanLifetime>();
        if let Ok(mut button) = world.get_entity_mut(self.scan_button) {
            button.remove::<InteractionDisabled>();
        }
        if let Some(text) = fill
            && let Some(mut value) = world.get_mut::<TextInputValue>(self.input)
        {
            value.0 = text;
            ui_widget::set_field_error(world, self.input, None);
            world.trigger(Activate { entity: self.submit });
        }
        if let Some(key) = feedback {
            let message = world.resource::<I18n>().t(key);
            world.trigger(ShowToast::warning(message));
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
pub(super) fn on_scan_requested(
    ev: On<Activate>,
    form: DialogForm,
    mut drafts: Query<&mut PairingDraft>,
    input: Query<(), With<TextInputContainer>>,
    dialogs: Query<&FindDeviceDialog>,
    submit: Query<(), With<FindDeviceSubmit>>,
    window: Query<&RawHandleWrapper, With<PrimaryWindow>>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    let button = ev.entity;
    let Some(root) = form.overlay(button) else { return };
    if !dialogs
        .get(root)
        .is_ok_and(|dialog| !dialog.closed && dialog.found.is_none())
    {
        return;
    }
    let Some(input) = form.field(button, |entity| input.contains(*entity)) else {
        return;
    };
    let Some(submit) = form.field(button, |entity| submit.contains(*entity)) else {
        return;
    };
    let Ok(window) = window.single() else {
        commands.trigger(ShowToast::warning(i18n.t("pairing-scan-unavailable")));
        return;
    };
    let Ok(mut draft) = drafts.get_mut(root) else { return };
    let Some(generation) = draft.begin_scan() else { return };
    let (lifetime, closed) = oneshot::channel();
    commands.entity(root).insert(ScanLifetime { _closed: lifetime });
    commands.entity(button).insert(InteractionDisabled);
    let window = window.clone();
    let receipt = ScanReceipt {
        root,
        input,
        scan_button: button,
        submit,
        generation,
    };
    commands.trigger(AsyncTask::spawn(async move |_ivk| {
        let mut commands = CommandQueue::default();
        let outcome = tokio::select! {
            _ = closed => return Ok(commands),
            outcome = pairing_scan::scan(window) => outcome,
        };
        commands.push(move |world: &mut World| receipt.apply(world, outcome));
        Ok(commands)
    }));
}

#[cfg(test)]
pub(in crate::ui::view::settings) fn submit_scan_fixture(
    world: &mut World,
    root: Entity,
    input: Entity,
    submit: Entity,
    code: String,
) {
    let Some(generation) = world
        .get_mut::<PairingDraft>(root)
        .and_then(|mut draft| draft.begin_scan())
    else {
        panic!("fixture opens the scanner from an editable form");
    };
    let scan_button = world.spawn((ChildOf(root), InteractionDisabled)).id();
    let receipt = ScanReceipt {
        root,
        input,
        scan_button,
        submit,
        generation,
    };
    ScanReceipt {
        generation: generation + 1,
        ..receipt
    }
    .apply(world, ScanOutcome::Text(code.clone()));
    assert!(
        world.get::<InteractionDisabled>(scan_button).is_some(),
        "stale receipt keeps the current scanner"
    );
    receipt.apply(world, ScanOutcome::Text(code.clone()));
    receipt.apply(world, ScanOutcome::Text(code));
    assert!(world.get::<InteractionDisabled>(scan_button).is_none());
}
