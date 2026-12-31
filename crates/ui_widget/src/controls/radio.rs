//! Standalone radio rows use the same native selection and focus model as
//! segmented controls. Their checked and disabled visuals belong to Flair.
use bevy::{
    ecs::spawn::{Spawn, SpawnRelated, SpawnableList},
    input_focus::tab_navigation::TabIndex,
    picking::{Pickable, hover::Hovered},
    prelude::*,
    ui_widgets::RadioButton,
};
use bevy_flair::prelude::ClassList;

/// The consumer sets Checked on the selected row and handles ValueChange<bool>.
pub fn radio<C: SpawnableList<ChildOf> + Send + Sync + 'static>(overrides: impl Bundle, label: C) -> impl Bundle {
    (
        RadioButton,
        Name::new("Radio"),
        Hovered::default(),
        TabIndex(0),
        Node::default(),
        ClassList::new("ly-radio"),
        overrides,
        Children::spawn((
            Spawn((
                Node::default(),
                ClassList::new("ly-radio-outline"),
                Pickable::IGNORE,
                children![(Node::default(), ClassList::new("ly-radio-mark"), Pickable::IGNORE)],
            )),
            label,
        )),
    )
}
