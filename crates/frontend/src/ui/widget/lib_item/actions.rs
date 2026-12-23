use crate::router_setup::*;
use crate::router_setup::{R_LIBRARY_DETAIL, ResLibraryDetailContext};
use bevy::prelude::*;
use std::result::Result::Ok as StdOk;
use ui_widget::TapActivate;

use super::{CatalogLibraryOpen, UiLibraryItem};

pub(super) fn open_lib_item(
    ev: On<TapActivate>,
    mut ctx: ResMut<ResLibraryDetailContext>,
    mut router: PageNavigator,
    query: Query<&UiLibraryItem>,
    links: Query<&ChildOf, With<CatalogLibraryOpen>>,
) {
    let target = ev.event_target();
    let item = links.get(target).map_or(target, ChildOf::parent);
    if let StdOk(item) = query.get(item) {
        info!("Library item clicked");
        ctx.meta = Some(item.meta.clone());
        ctx.endpoint_id = item.endpoint_id.clone();
        let params = library_detail_args(&item.meta, item.endpoint_id.as_deref());
        if let Err(err) = router.push(page_location(R_LIBRARY_DETAIL, params)) {
            error!(?err, "open library detail failed");
        }
    }
}

pub(super) fn open_local_library_actions(
    ev: On<TapActivate>,
    mut commands: Commands,
    parents: Query<&ChildOf>,
    cards: Query<(&UiLibraryItem, &super::variants::LocalLibraryActions)>,
) {
    let Some((item, state)) = parents
        .iter_ancestors(ev.event_target())
        .find_map(|owner| cards.get(owner).ok())
    else {
        return;
    };
    commands.trigger(crate::ui::ui_event::OpenLocalLibraryActionsDialog {
        opener: ev.entity,
        library_id: item.meta.id.clone(),
        library_name: item.meta.name.clone(),
        source: state.source.clone(),
        fallback_music_count: state.music_count,
    });
}
