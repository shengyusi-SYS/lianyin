use bevy::prelude::*;
use std::ops::Range;

use super::CardDimensions;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedCardLayout {
    pub columns: usize,
    pub dims: CardDimensions,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MobileLockState {
    Pending,
    Locked(ResolvedCardLayout),
    Suppressed,
}

impl Default for MobileLockState {
    fn default() -> Self {
        Self::Pending
    }
}

#[derive(Component, Default)]
pub struct PooledCardGridState {
    pub visible_range: Range<usize>,
    pub container_height: f32,
    pub mobile_lock_state: MobileLockState,
}
