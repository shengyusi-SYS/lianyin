//! 设备授权草稿与展示。编辑和只读共用同一组能力，依赖关系交给业务层归一化。

use super::super::{network_relation_label, network_role_label, remote_card};
use super::{
    OpenPermissionDialog, PermissionDialogSubmitMode, permission_basics_row, permission_dialog_description_key,
    permission_dialog_role_label_key, permission_dialog_shows_custom_relation, permission_section_heading,
};
use crate::{
    i18n::I18n,
    plugin::svg_icon::SvgIconsArc,
    ui::widget::setting_row::{mount_settings_row, settings_row_with_real_select},
};
use bevy::{
    prelude::*,
    ui_widgets::{Activate, ValueChange, observe},
};
use bevy_flair::prelude::ClassList;
use fluent_bundle::FluentArgs;
use lianyin_share::structs::permission::{DeviceRole, Permissions, UserRelation, compute_tag_permissions};
use ui_widget::{SelectChanged, SelectOption, SelectProps, ThemeTextColor, design_system as ds, tokens};

// 远端音频控制和编组在当前产品中合为一项，读取时仍须同时具备两位。
const CONTROL: Permissions = Permissions::HW_CONTROL.union(Permissions::SYS_GROUPING);
const LIBRARY: &str = "settings-network-permission-category-library";
const HARDWARE: &str = "settings-network-permission-category-hardware";
const OPTIONS: [(Permissions, &str, &str); 8] = [
    (Permissions::LIB_READ_META, LIBRARY, "lib-read-meta"),
    (Permissions::LIB_READ_DETAIL, LIBRARY, "lib-read-detail"),
    (Permissions::LIB_STREAM_AUDIO, LIBRARY, "lib-stream-audio"),
    (Permissions::LIB_DOWNLOAD_ORIGINAL, LIBRARY, "lib-download-original"),
    (
        Permissions::AUDIO_SOURCE_READ,
        "settings-network-permission-category-resources",
        "audio-source-read",
    ),
    (Permissions::HW_ENUMERATE, HARDWARE, "hw-enumerate"),
    (CONTROL, HARDWARE, "hw-control"),
    (Permissions::HW_OCCUPY, HARDWARE, "hw-occupy"),
];

fn normalize_custom_permissions(perms: Permissions) -> Permissions {
    let exposed = OPTIONS
        .iter()
        .fold(Permissions::empty(), |mask, (flag, ..)| mask | *flag);
    let mut result = (perms & exposed).normalize();
    result.set(Permissions::SYS_GROUPING, result.contains(Permissions::HW_CONTROL));
    result
}

fn count(perms: Permissions) -> usize {
    OPTIONS.iter().filter(|(flag, ..)| perms.contains(*flag)).count()
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub(super) struct PermissionDraft {
    pub(super) role: DeviceRole,
    pub(super) relation: UserRelation,
    custom: Permissions,
}

impl PermissionDraft {
    pub(super) fn new(event: &OpenPermissionDialog) -> Self {
        let role = event.granted_role.unwrap_or(DeviceRole::Full);
        let relation = event.granted_relation.unwrap_or(UserRelation::Friend);
        let custom = event
            .initial_permissions
            .unwrap_or_else(|| compute_tag_permissions(role, UserRelation::Custom));
        let mut draft = Self { role, relation, custom };
        draft.normalize();
        draft
    }

    fn normalize(&mut self) {
        if self.relation == UserRelation::Custom {
            self.custom = normalize_custom_permissions(self.custom & self.role.base_permissions());
        }
    }

    pub(super) fn permissions(self) -> Permissions {
        if self.relation == UserRelation::Custom {
            self.custom
        } else {
            compute_tag_permissions(self.role, self.relation)
        }
    }

    pub(super) fn same_grant(self, original: Self) -> bool {
        self.role == original.role && self.relation == original.relation && self.permissions() == original.permissions()
    }

    fn available(self, flag: Permissions) -> bool {
        self.role.base_permissions().contains(flag) && (self.custom | flag).normalize().contains(flag)
    }
}

#[derive(Clone, Copy)]
struct Editor {
    form: Entity,
    preview: Entity,
}

impl Editor {
    fn edit(self, commands: &mut Commands, focus: Entity, change: impl FnOnce(&mut PermissionDraft) + Send + 'static) {
        commands.queue(move |world: &mut World| {
            let Some(mut current) = world.get_mut::<PermissionDraft>(self.form) else {
                return;
            };
            let mut next = *current;
            change(&mut next);
            next.normalize();
            if current.set_if_neq(next) {
                self.render(world, focus, next);
            }
        });
    }

    fn render(self, world: &mut World, focus: Entity, draft: PermissionDraft) {
        let i18n = world.resource::<I18n>().clone();
        let custom = draft.relation == UserRelation::Custom;
        let (section, created) = ui_widget::show_retained_section(world, self.preview, custom, focus);
        if custom {
            if created {
                self.mount_custom(world, section, &i18n);
            }
            let rows = *world.get::<CustomRows>(section).unwrap();
            for (toggle, (flag, ..)) in rows.toggles.into_iter().zip(OPTIONS) {
                ds::set_checked(world, toggle, draft.custom.contains(flag));
                ds::set_disabled(world, toggle, !draft.available(flag));
            }
            let mut args = FluentArgs::new();
            args.set("enabled", count(draft.custom));
            args.set("total", count(draft.role.base_permissions()));
            set_text(
                world,
                rows.summary,
                i18n.t_args("settings-network-permission-custom-summary", &args),
            );
        } else {
            if created {
                mount_preset(world, section, &i18n);
            }
            let preset = *world.get::<Preset>(section).unwrap();
            let mut args = FluentArgs::new();
            args.set("role", network_role_label(&i18n, draft.role));
            args.set("relation", network_relation_label(&i18n, draft.relation));
            let perms = draft.permissions();
            set_text(
                world,
                preset.heading,
                i18n.t_args("settings-network-permission-preview", &args),
            );
            set_text(world, preset.library, perm_lib_desc(&i18n, perms));
            set_text(world, preset.hardware, perm_hw_desc(&i18n, perms));
        }
    }

    fn mount_custom(self, world: &mut World, section: Entity, i18n: &I18n) {
        world.get_mut::<Node>(section).unwrap().row_gap = Val::Px(12.);
        world.entity_mut(section).with_children(|body| {
            let bar = body
                .spawn(Node {
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::SpaceBetween,
                    ..default()
                })
                .id();
            let summary = body
                .world_mut()
                .spawn((ChildOf(bar), permission_section_heading(String::new())))
                .id();
            body.world_mut().spawn((
                ChildOf(bar),
                ds::labelled_button(i18n.t("settings-network-permission-reset"), ds::ButtonKind::Ghost, None),
                observe(move |event: On<Activate>, mut commands: Commands| {
                    self.edit(&mut commands, event.entity, |draft| {
                        draft.custom = compute_tag_permissions(draft.role, UserRelation::Custom);
                    });
                }),
            ));
            let toggles = permission_rows(body, i18n, |label, flag| {
                ds::switch_control(
                    label,
                    observe(move |event: On<ValueChange<bool>>, mut commands: Commands| {
                        let value = event.value;
                        self.edit(&mut commands, event.source, move |draft| draft.custom.set(flag, value));
                    }),
                )
            });
            body.world_mut()
                .entity_mut(section)
                .insert(CustomRows { summary, toggles });
        });
    }
}

#[derive(Component, Clone, Copy)]
struct CustomRows {
    summary: Entity,
    toggles: [Entity; OPTIONS.len()],
}

#[derive(Component, Clone, Copy)]
struct Preset {
    heading: Entity,
    library: Entity,
    hardware: Entity,
}

fn set_text(world: &mut World, id: Entity, value: String) {
    world.get_mut::<Text>(id).unwrap().set_if_neq(Text::new(value));
}

fn mount_preset(world: &mut World, section: Entity, i18n: &I18n) {
    world
        .entity_mut(section)
        .insert(ClassList::new("network-permission-inset"))
        .with_children(|body| {
            let heading = body.spawn(permission_section_heading(String::new())).id();
            let library = permission_basics_row(body, i18n.t("settings-network-permission-library"), String::new());
            let hardware = permission_basics_row(body, i18n.t("settings-network-permission-device"), String::new());
            body.world_mut().entity_mut(section).insert(Preset {
                heading,
                library,
                hardware,
            });
        });
}

pub(super) fn spawn_editor(
    body: &mut ChildSpawner,
    form: Entity,
    submit_mode: PermissionDialogSubmitMode,
    icons: SvgIconsArc,
    i18n: &I18n,
) {
    let draft = *body.world_mut().get::<PermissionDraft>(form).unwrap();
    body.spawn((
        Text::new(i18n.t(permission_dialog_description_key(submit_mode))),
        bevy::text::LineHeight::RelativeToFont(1.65),
        ui_widget::ui_text_font(13.0),
        ThemeTextColor(tokens::TEXT_MUTED),
    ));
    let selects = body
        .spawn((
            ClassList::new("ly-preference-group network-permission-options"),
            Node::default(),
        ))
        .id();
    let preview = body
        .spawn(Node {
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.,
            ..default()
        })
        .id();
    let editor = Editor { form, preview };
    let relations = if permission_dialog_shows_custom_relation(submit_mode) {
        USER_RELATIONS
    } else {
        &USER_RELATIONS[..USER_RELATIONS.len() - 1]
    };
    body.world_mut().entity_mut(selects).with_children(|group| {
        group.spawn(settings_row_with_real_select(
            i18n.t(permission_dialog_role_label_key(submit_mode)),
            "",
            SelectProps {
                chevron: Some(icons.chevron_down().0),
                ..permission_options(DEVICE_ROLES, draft.role, |value| network_role_label(i18n, value))
            },
            observe(move |event: On<SelectChanged>, mut commands: Commands| {
                if let Some(role) = selected_permission_option(DEVICE_ROLES, &event.value) {
                    editor.edit(&mut commands, event.source, move |draft| draft.role = role);
                }
            }),
            false,
        ));
        group.spawn(settings_row_with_real_select(
            i18n.t("settings-network-permission-peer-relation"),
            "",
            SelectProps {
                chevron: Some(icons.chevron_down().0),
                ..permission_options(relations, draft.relation, |value| network_relation_label(i18n, value))
            },
            observe(move |event: On<SelectChanged>, mut commands: Commands| {
                if let Some(relation) = selected_permission_option(relations, &event.value) {
                    editor.edit(&mut commands, event.source, move |draft| draft.relation = relation);
                }
            }),
            true,
        ));
    });
    editor.render(body.world_mut(), selects, draft);
}

pub(super) fn spawn_readonly(body: &mut ChildSpawner, permissions: Permissions, i18n: &I18n) {
    permission_rows(body, i18n, |_, flag| {
        let granted = permissions.contains(flag);
        let status_key = if granted {
            "settings-network-permission-granted"
        } else {
            "settings-network-permission-not-granted"
        };
        remote_card::status_badge(
            i18n.t(status_key),
            if granted { tokens::ACCENT } else { tokens::TEXT_MUTED },
            if granted {
                tokens::ACCENT_DIM
            } else {
                tokens::BG_TERTIARY
            },
        )
    });
}

fn permission_rows<T: Bundle>(
    body: &mut ChildSpawner,
    i18n: &I18n,
    control: impl Fn(String, Permissions) -> T,
) -> [Entity; OPTIONS.len()] {
    let mut group = None;
    OPTIONS.map(|(flag, category, key)| {
        let container = match group {
            Some((current, container)) if current == category => container,
            _ => {
                let section = body
                    .spawn(Node {
                        flex_direction: FlexDirection::Column,
                        row_gap: Val::Px(6.),
                        flex_shrink: 0.,
                        ..default()
                    })
                    .with_child(permission_section_heading(i18n.t(category)))
                    .id();
                let id = body
                    .world_mut()
                    .spawn((
                        ChildOf(section),
                        Node::default(),
                        ClassList::new("ly-preference-group network-permission-options"),
                    ))
                    .id();
                group = Some((category, id));
                id
            }
        };
        let label = i18n.t(&format!("settings-network-permission-def-{key}-label"));
        let description = i18n.t(&format!("settings-network-permission-def-{key}-desc"));
        let control = control(label.clone(), flag);
        mount_settings_row(body.world_mut(), container, label, description, control)
    })
}

const DEVICE_ROLES: &[(&str, DeviceRole)] = &[
    ("full", DeviceRole::Full),
    ("library", DeviceRole::Library),
    ("player", DeviceRole::Player),
];
const USER_RELATIONS: &[(&str, UserRelation)] = &[
    ("family", UserRelation::Family),
    ("friend", UserRelation::Friend),
    ("guest", UserRelation::Guest),
    ("custom", UserRelation::Custom),
];

fn permission_options<T: Copy + Eq>(options: &[(&str, T)], selected: T, label: impl Fn(T) -> String) -> SelectProps {
    SelectProps {
        options: options
            .iter()
            .map(|&(key, value)| SelectOption::new(key, label(value)))
            .collect(),
        selected: options
            .iter()
            .find(|&&(_, value)| value == selected)
            .map(|&(key, _)| key.to_owned()),
        ..default()
    }
}

fn selected_permission_option<T: Copy>(options: &[(&str, T)], key: &str) -> Option<T> {
    options
        .iter()
        .find(|&&(option, _)| option == key)
        .map(|&(_, value)| value)
}

fn perm_lib_desc(i18n: &crate::i18n::I18n, perms: Permissions) -> String {
    if perms.contains(Permissions::LIB_STREAM_AUDIO | Permissions::LIB_READ_DETAIL) {
        i18n.t("settings-network-perm-lib-stream")
    } else if perms.contains(Permissions::LIB_READ_META) {
        i18n.t("settings-network-perm-browse-only")
    } else {
        i18n.t("settings-network-perm-none")
    }
}

fn perm_hw_desc(i18n: &crate::i18n::I18n, perms: Permissions) -> String {
    let perms = perms.normalize();
    let can_control_and_group = perms.contains(Permissions::HW_CONTROL | Permissions::SYS_GROUPING);
    if can_control_and_group && perms.contains(Permissions::HW_OCCUPY) {
        i18n.t("settings-network-perm-hw-occupy")
    } else if can_control_and_group {
        i18n.t("settings-network-perm-hw-control")
    } else if perms.contains(Permissions::HW_ENUMERATE) {
        i18n.t("settings-network-perm-browse-only")
    } else {
        i18n.t("settings-network-perm-none")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_custom_grant_respects_role_and_control_dependencies() {
        let mut draft = PermissionDraft {
            role: DeviceRole::Full,
            relation: UserRelation::Custom,
            custom: Permissions::all(),
        };
        draft.normalize();
        assert_eq!(count(draft.custom), 8);
        assert!(draft.custom.contains(CONTROL));
        draft.custom.remove(Permissions::HW_ENUMERATE);
        draft.normalize();
        assert!(!draft.custom.intersects(CONTROL | Permissions::HW_OCCUPY));
        assert!(!draft.available(CONTROL));
        draft.role = DeviceRole::Library;
        draft.normalize();
        assert_eq!(count(draft.custom), 5);
        draft.role = DeviceRole::Player;
        draft.custom = Permissions::all();
        draft.normalize();
        assert_eq!(count(draft.custom), 3);
        assert!(!draft.available(Permissions::HW_OCCUPY));
    }

    #[test]
    fn custom_permissions_keep_only_visible_capabilities_and_grouping_backing_bit() {
        let expected = Permissions::LIB_READ_META
            | Permissions::LIB_READ_DETAIL
            | Permissions::LIB_STREAM_AUDIO
            | Permissions::LIB_DOWNLOAD_ORIGINAL
            | Permissions::AUDIO_SOURCE_READ
            | Permissions::HW_ENUMERATE
            | Permissions::HW_CONTROL
            | Permissions::HW_OCCUPY
            | Permissions::SYS_GROUPING;

        assert_eq!(normalize_custom_permissions(Permissions::all()), expected);
    }
}
