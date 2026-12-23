use bevy::prelude::*;

#[derive(Component, Clone, Copy, Default)]
pub enum PooledCardGridBinding {
    #[default]
    SelfOwned,
    External {
        scroll_owner: Entity,
        viewport_owner: Entity,
    },
}
