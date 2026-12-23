//! Static visual identity used by the audio page and its detail dialogs.
use bevy::{ecs::relationship::RelatedSpawner, prelude::*};
use bevy_resvg::prelude::UiSvg;
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, tokens};

#[derive(Clone, Copy)]
pub(crate) enum AudioEntityKind {
    Zone,
    Output,
}

fn glyph_scene(kind: AudioEntityKind) -> impl Scene {
    let (size, radius) = match kind {
        AudioEntityKind::Zone => (44., percent(50)),
        AudioEntityKind::Output => (40., px(6)),
    };
    bsn! {
        Node {
            width: px(size),
            height: px(size),
            flex_shrink: 0.,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            border_radius: BorderRadius::all(radius),
        }
    }
}

pub(crate) fn entity_glyph(kind: AudioEntityKind, icon: Option<UiSvg>) -> impl Bundle {
    (
        Name::new("AudioEntityGlyph"),
        Children::spawn(SpawnWith(move |children: &mut RelatedSpawner<ChildOf>| {
            let entity = children.target_entity();
            // AssetPlugin + ScenePlugin supply the ScenePatch runtime. The
            // typed Node-only scene has no asset/entity references and is
            // evaluated once at mount, never during refresh.
            children
                .world_mut()
                .entity_mut(entity)
                .apply_scene(glyph_scene(kind))
                .expect("typed audio glyph scene");
            children
                .world_mut()
                .entity_mut(entity)
                .insert(ThemeBackgroundColor(match kind {
                    AudioEntityKind::Output => tokens::TRANSPARENT,
                    _ => tokens::ZONE_SOFT,
                }));
            if let Some(icon) = icon {
                let size = match kind {
                    AudioEntityKind::Zone => 20.,
                    AudioEntityKind::Output => 22.,
                };
                children.spawn((
                    bevy::picking::Pickable::IGNORE,
                    icon,
                    Node {
                        width: px(size),
                        height: px(size),
                        flex_shrink: 0.,
                        ..default()
                    },
                    ThemeTextColor(tokens::ZONE_SECONDARY),
                ));
            }
        })),
    )
}
