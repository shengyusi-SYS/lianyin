use super::{
    MusiclistLikeChoice, MusiclistLikeIconFilled, MusiclistLikeIconOutline, MusiclistLikeIconSlot,
    MusiclistTargetChoice,
};
use crate::{i18n::I18n, plugin::svg_icon::ResSvgIcons, ui::widget::picker_dialog};
use bevy::{
    a11y::AccessibilityNode,
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Activate, observe},
};
use lianyin_share::structs::music_list::MusicList;
use ui_widget::design_system::{self as ds, ButtonKind};

pub(super) fn mount(
    world: &mut World,
    overlay: Entity,
    like: MusiclistLikeChoice,
    favorites_label: String,
    targets: Vec<MusicList>,
) -> bool {
    let i18n = world.resource::<I18n>().clone();
    let title = i18n.t("musiclist-target-picker-title");
    let Some(shell) = picker_dialog::mount(
        world,
        overlay,
        "MusiclistTargetPickerDialog",
        title,
        "ordinary-saved-target",
    ) else {
        return false;
    };
    world.entity_mut(shell.header).with_child((
        Name::new("MusiclistTargetPickerCancel"),
        ds::labelled_button(i18n.t("cancel"), ButtonKind::Ghost, None),
        observe(move |_: On<Activate>, mut commands: Commands| {
            commands.trigger(ui_widget::RequestDialogClose { entity: overlay });
        }),
    ));
    world.entity_mut(shell.footer).insert(Node {
        display: Display::None,
        ..default()
    });
    let music_id = like.music_id.clone();
    let generation = like.generation;
    let liked = like.is_liked;
    let icons = world.get_resource::<ResSvgIcons>().map(|icons| icons.icons.clone());
    world.entity_mut(shell.body).with_children(|body| {
        if liked.is_none() {
            body.spawn((
                Text(i18n.t("musiclist-target-like-unavailable")),
                ui_widget::ui_text_font(13.0),
                ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_MUTED),
            ));
        }
        let mut accessibility = accesskit::Node::new(accesskit::Role::Button);
        accessibility.set_label(favorites_label.clone());
        if let Some(liked) = liked {
            accessibility.set_toggled(if liked {
                accesskit::Toggled::True
            } else {
                accesskit::Toggled::False
            });
        }
        let mut favorite = body.spawn((choice_button(favorites_label), like, AccessibilityNode(accessibility)));
        if liked.is_none() {
            favorite.insert(InteractionDisabled);
        }
        if let Some(icons) = icons {
            favorite.with_child((
                MusiclistLikeIconSlot,
                Node {
                    width: Val::Px(16.0),
                    height: Val::Px(16.0),
                    flex_shrink: 0.0,
                    ..default()
                },
                children![
                    (MusiclistLikeIconOutline, heart(icons.heart(), liked != Some(true))),
                    (
                        MusiclistLikeIconFilled,
                        heart(icons.heart_filled(), liked == Some(true))
                    ),
                ],
            ));
        }
        for target in targets {
            body.spawn((
                choice_button(target.name),
                MusiclistTargetChoice {
                    musiclist_id: target.id,
                    music_id: music_id.clone(),
                    generation,
                },
            ));
        }
    });
    true
}

fn choice_button(label: String) -> impl Bundle {
    let (button, hover, tab, mut classes) = ds::button_root(ButtonKind::Ghost);
    classes.add("ordinary-saved-target-choice");
    (
        button,
        hover,
        tab,
        classes,
        Node::default(),
        children![ds::button_label(label)],
    )
}

fn heart(icon: bevy_resvg::prelude::UiSvg, shown: bool) -> impl Bundle {
    (
        icon,
        Node {
            position_type: PositionType::Absolute,
            width: Val::Px(16.0),
            height: Val::Px(16.0),
            ..default()
        },
        TextColor::default(),
        Pickable::IGNORE,
        if shown {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        },
    )
}
