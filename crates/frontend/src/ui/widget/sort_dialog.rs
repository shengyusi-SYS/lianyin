use crate::{i18n::I18n, plugin::svg_icon::ResSvgIcons, ui::popup::PopupLayer};
use bevy::{
    a11y::AccessibilityNode,
    input_focus::AutoFocus,
    prelude::*,
    ui_widgets::{Activate, RequestClose},
};
use bevy_flair::prelude::ClassList;
use ui_widget::design_system::{self as ds, ButtonKind};

#[derive(Clone)]
pub struct SortDialogOption {
    pub label: String,
    pub is_current: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SortDialogPresentation {
    Catalog,
    Queue,
}

#[derive(Event)]
pub struct OpenSortDialog {
    pub opener: Entity,
    pub options: Vec<SortDialogOption>,
    pub page_tag: &'static str,
    pub presentation: SortDialogPresentation,
}

#[derive(Event)]
pub struct SortSelected {
    pub index: usize,
    pub page_tag: &'static str,
}

pub(crate) fn on_open_sort_dialog(
    event: On<OpenSortDialog>,
    mut commands: Commands,
    popup_layers: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
) {
    let Ok(popup) = popup_layers.single() else { return };
    let opener = event.opener;
    let page_tag = event.page_tag;
    let catalog = event.presentation == SortDialogPresentation::Catalog;
    let title = i18n.t("sort-dialog-title");
    let close_label = i18n.t("close");
    let options = event.options.clone();
    let check = icons.icons.check();
    let close_icon = icons.icons.x();

    commands.queue(move |world: &mut World| {
        if !world.entities().contains(popup) || !world.entities().contains(opener) {
            return;
        }
        let heading = title.clone();
        let close = catalog.then(|| {
            bsn! {
                @ds::modal_close_button(close_label, close_icon) Name::new("sort-dialog-close")
            }
        });
        let Some(ds::MountedDialog { root, slots: shell, .. }) = crate::ui::popup::mount_standard_dialog(
            world,
            popup,
            opener,
            "sort",
            title,
            "ordinary-sort-dialog",
            bsn_list! {
                Text(heading) ClassList::new("ly-dialog-title") template(|_| Ok(AutoFocus))
                -- {close}
            },
        ) else {
            return;
        };
        ui_widget::focus::set_display(world, shell.footer, Display::None, opener);
        crate::ui::popup::dialog_slot(world, shell.body, "ordinary-sort-body")
            .insert(Name::new("sort_dialog_options"))
            .with_children(|rows| {
                for (index, option) in options.into_iter().enumerate() {
                    let current = catalog && option.is_current;
                    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Ghost);
                    classes.add("ordinary-sort-option");
                    if current {
                        classes.add("is-current");
                    }
                    let mut accessible = accesskit::Node::new(accesskit::Role::Button);
                    accessible.set_label(option.label.clone());
                    if catalog {
                        accessible.set_toggled(if current {
                            accesskit::Toggled::True
                        } else {
                            accesskit::Toggled::False
                        });
                    }
                    rows.spawn((
                        button,
                        hovered,
                        tab,
                        classes,
                        AccessibilityNode(accessible),
                        Node::default(),
                        children![ds::button_label(option.label)],
                    ))
                    .with_children(|row| {
                        if current {
                            row.spawn((Name::new("sort-current-mark"), ds::button_icon(check.clone())));
                        }
                    })
                    .observe(move |_: On<Activate>, mut commands: Commands| {
                        commands.trigger(RequestClose { source: root });
                        commands.trigger(SortSelected { index, page_tag });
                    });
                }
            });
    });
}
