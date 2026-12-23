//! Display hints carry no relationship authority. Source receipt revokes old
//! reads immediately; the existing UI query owners consume the retained demand.
use bevy::prelude::*;
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Default, Debug)]
struct State {
    clients_revision: u64,
    devices_revision: u64,
    pending: PendingDisplayInvalidation,
}

#[derive(Default, Debug)]
pub(crate) struct PendingDisplayInvalidation {
    pub(crate) clients: bool,
    pub(crate) devices: bool,
    pub(crate) refresh_pending: bool,
}

#[derive(Resource, Clone, Default, Debug)]
pub(crate) struct DisplayInvalidation(Arc<Mutex<State>>);

impl DisplayInvalidation {
    pub(crate) fn browse_sources_changed(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.clients_revision = state
            .clients_revision
            .checked_add(1)
            .expect("display revision exhausted");
        state.pending.clients = true;
    }

    pub(crate) fn clients_changed(&self, refresh_pending: bool) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.clients_revision = state
            .clients_revision
            .checked_add(1)
            .expect("display revision exhausted");
        state.devices_revision = state
            .devices_revision
            .checked_add(1)
            .expect("display revision exhausted");
        state.pending.clients = true;
        state.pending.devices = true;
        state.pending.refresh_pending |= refresh_pending;
    }

    pub(crate) fn devices_changed(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.devices_revision = state
            .devices_revision
            .checked_add(1)
            .expect("display revision exhausted");
        state.pending.devices = true;
    }

    pub(crate) fn take(&self) -> PendingDisplayInvalidation {
        std::mem::take(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner).pending)
    }

    pub(crate) fn client_read(&self) -> DisplayRead {
        self.read(false)
    }

    pub(crate) fn device_read(&self) -> DisplayRead {
        self.read(true)
    }

    fn read(&self, devices: bool) -> DisplayRead {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        DisplayRead(Some((
            self.clone(),
            devices,
            if devices {
                state.devices_revision
            } else {
                state.clients_revision
            },
        )))
    }
}

/// Qualification for an existing owner, independent of paused World schedules.
#[derive(Clone, Default, Debug)]
pub(crate) struct DisplayRead(Option<(DisplayInvalidation, bool, u64)>);

impl DisplayRead {
    pub(crate) fn devices(world: &World) -> Self {
        world
            .get_resource::<DisplayInvalidation>()
            .map(DisplayInvalidation::device_read)
            .unwrap_or_default()
    }

    pub(crate) fn is_current(&self) -> bool {
        self.0.as_ref().is_none_or(|(source, devices, revision)| {
            let state = source.0.lock().unwrap_or_else(PoisonError::into_inner);
            *revision
                == if *devices {
                    state.devices_revision
                } else {
                    state.clients_revision
                }
        })
    }
}
