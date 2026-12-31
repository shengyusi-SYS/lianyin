//! 新建与编辑共用的歌单字段。封面选择绑定本次表单的预览节点。
use bevy::{
    asset::RenderAssetUsages,
    ecs::world::CommandQueue,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    ui_widgets::Activate,
};
use lianyin_share::structs::{
    filesystem::{BrowserFilter, BrowserSelectionMode},
    music_list::MusicList,
};
use ui_widget::{
    ThemeBackgroundColor, ThemeTextColor,
    design_system::{ButtonKind, labelled_button},
    dialog_field_with_hint, tokens,
};

use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::SvgIconsArc},
    ui::widget::{
        folder_browser::{BrowserSelected, OpenPathBrowser, PathBrowserPurpose},
        pooled_card_grid::{PooledCardCover, PooledCardCoverFallback, RemoteCoverContext},
        user_text_input,
    },
};

#[derive(Component)]
pub(crate) struct DetailNameInput;

/// Readiness is independent of in-flight saves. A reply must restore the
/// current draft's button state, even if the name changed during the request.
#[derive(Component, Default)]
pub(crate) struct Submit {
    pub(crate) blank: bool,
    pub(crate) pending: bool,
}

pub(crate) fn set_pending(world: &mut World, button: Entity, pending: bool) {
    let blank = world.get_mut::<Submit>(button).is_some_and(|mut action| {
        action.pending = pending;
        action.blank
    });
    ui_widget::design_system::set_disabled(world, button, pending || blank);
}

fn on_name_edit(
    edit: On<ui_widget::TextInputEdited>,
    inputs: Query<&ui_widget::TextInputValue>,
    form: ui_widget::DialogForm,
    mut actions: Query<&mut Submit>,
    mut commands: Commands,
) {
    let field = edit.event_target();
    let Ok(input) = inputs.get(field) else { return };
    let Some(button) = form.field(field, |entity| actions.contains(*entity)) else {
        return;
    };
    let mut submit = actions.get_mut(button).unwrap();
    let blank = input.0.trim().is_empty();
    if submit.blank != blank {
        submit.blank = blank;
        if !submit.pending {
            commands.queue(move |world: &mut World| ui_widget::design_system::set_disabled(world, button, blank));
        }
    }
}

#[derive(Component)]
pub(crate) struct DetailDescriptionInput;

#[derive(Component)]
pub(crate) struct DetailNoteInput;

#[derive(Component)]
pub(crate) struct DetailCoverSelectButton;

#[derive(Component, Default)]
pub(crate) struct MusiclistCoverPreview {
    // Saving may start before the thumbnail finishes. A rejected pick keeps the last valid cover.
    loading: Option<String>,
    displayed: Option<String>,
}

impl MusiclistCoverPreview {
    pub(crate) fn selected_path(&self) -> Option<&str> {
        self.loading.as_deref().or(self.displayed.as_deref())
    }
}

const MUSICLIST_COVER_PREVIEW_MAX_DIMENSION: u32 = 512;

/// Borrowed while reading the mounted form, owned only for a submitted draft.
#[derive(Default, PartialEq, Eq)]
pub(crate) struct Draft<T> {
    pub name: Option<T>,
    pub description: Option<T>,
    pub note: Option<T>,
    pub cover: Option<T>,
}

impl Draft<&str> {
    pub fn normalized(self) -> Result<Draft<String>, lianyin_share::user_text::UserTextValidationError> {
        use lianyin_share::user_text::{normalize_description, normalize_note, normalize_required_name};

        Ok(Draft {
            name: self.name.map(normalize_required_name).transpose()?,
            description: self.description.map(normalize_description).transpose()?,
            note: self.note.map(normalize_note).transpose()?,
            cover: self.cover.map(str::to_owned),
        })
    }
}

pub(crate) fn read(world: &World, content: Entity) -> Draft<&str> {
    let mut draft = Draft::default();
    let mut descendants = vec![content];
    while let Some(entity) = descendants.pop() {
        if let Some(children) = world.get::<Children>(entity) {
            descendants.extend(children.iter());
        }
        if let Some(value) = world.get::<ui_widget::TextInputValue>(entity) {
            if world.get::<DetailNameInput>(entity).is_some() {
                draft.name = Some(value.0.as_str());
            } else if world.get::<DetailDescriptionInput>(entity).is_some() {
                draft.description = Some(value.0.as_str());
            } else if world.get::<DetailNoteInput>(entity).is_some() {
                draft.note = Some(value.0.as_str());
            }
        } else if let Some(preview) = world.get::<MusiclistCoverPreview>(entity) {
            draft.cover = preview.selected_path();
        }
    }
    draft
}

pub(crate) fn local_editor(
    musiclist: MusicList,
    fixed_name: Option<String>,
    i18n: I18n,
    icons: SvgIconsArc,
) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(12.0),
            width: Val::Percent(100.0),
            flex_shrink: 0.0,
            ..default()
        },
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            let field_name = i18n.t("musiclist-field-name");
            if let Some(name) = fixed_name {
                parent.spawn(readonly_field(field_name, missing_value(&i18n, &name)));
            } else {
                parent.spawn(ui_widget::dialog_field(
                    &field_name,
                    (
                        DetailNameInput,
                        bevy::ui_widgets::observe(on_name_edit),
                        ui_widget::dialog_input(ui_widget::TextInputProps {
                            placeholder: i18n.t("musiclist-name-placeholder"),
                            initial_value: musiclist.name,
                            ..user_text_input::required_name()
                        }),
                    ),
                ));
            }
            parent.spawn(cover_field(&i18n, true, musiclist.cover, None, icons));
            let hint = if crate::local_preview(parent.world_mut()) {
                "musiclist-description-full-edition-hint"
            } else {
                "musiclist-description-public-hint"
            };
            parent.spawn(dialog_field_with_hint(
                i18n.t("musiclist-field-description"),
                i18n.t(hint),
                ui_widget::TextInputProps {
                    initial_value: musiclist.description,
                    ..user_text_input::description()
                },
                DetailDescriptionInput,
            ));
            parent.spawn(note_field(&i18n, musiclist.note));
        })),
    )
}

pub(crate) fn note_field(i18n: &I18n, note: String) -> impl Bundle + use<> {
    dialog_field_with_hint(
        i18n.t("musiclist-field-note"),
        i18n.t("musiclist-note-private-hint"),
        ui_widget::TextInputProps {
            initial_value: note,
            ..user_text_input::note()
        },
        DetailNoteInput,
    )
}

pub(crate) fn missing_value(i18n: &crate::i18n::I18n, value: &str) -> String {
    if value.trim().is_empty() {
        i18n.t("musiclist-empty-value")
    } else {
        value.to_string()
    }
}

pub(crate) fn readonly_field(label: String, value: String) -> impl Bundle {
    readonly_field_content(label, Text::new(value))
}

pub(crate) fn readonly_field_content(label: String, value: impl Bundle) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(4.0),
            column_gap: Val::Px(4.0),
            ..default()
        },
        children![
            (
                Text::new(label),
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    weight: bevy::text::FontWeight::SEMIBOLD,
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ),
            (
                value,
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        ..default()
                    },
                    bevy::text::LineHeight::RelativeToFont(1.625),
                ),
                ThemeTextColor(tokens::TEXT_PRIMARY),
            ),
        ],
    )
}

pub(crate) fn cover_field(
    i18n: &I18n,
    editable: bool,
    cover_hash: String,
    remote_context: Option<RemoteCoverContext>,
    icons: SvgIconsArc,
) -> impl Bundle + use<> {
    let label = i18n.t("musiclist-cover");
    let select = editable.then(|| i18n.t("musiclist-select-image"));
    (
        Node {
            align_items: AlignItems::Center,
            column_gap: Val::Px(12.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |row: &mut ChildSpawner| {
            let mut node = row.spawn((
                ImageNode::default(),
                Node {
                    width: Val::Px(64.0),
                    height: Val::Px(64.0),
                    border_radius: BorderRadius::all(Val::Px(8.0)),
                    overflow: Overflow::clip(),
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    flex_shrink: 0.0,
                    ..default()
                },
                ThemeBackgroundColor(tokens::BG_TERTIARY),
                children![(
                    PooledCardCoverFallback,
                    icons.music(),
                    Node {
                        width: Val::Px(24.0),
                        height: Val::Px(24.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_SECONDARY),
                )],
            ));
            let preview = node.id();
            node.insert(PooledCardCover::new(cover_hash, remote_context));
            if editable {
                node.insert(MusiclistCoverPreview::default());
            }
            row.spawn(ui_widget::dialog_field_group(4.0)).with_children(|col| {
                col.spawn(ui_widget::dialog_field_label(label));
                if let Some(select) = select {
                    col.spawn((
                        DetailCoverSelectButton,
                        labelled_button(select, ButtonKind::Secondary, None),
                        cover_select_button_observer(preview),
                    ));
                }
            });
        })),
    )
}

fn cover_select_button_observer(preview: Entity) -> impl Bundle {
    bevy::ui_widgets::observe(move |_ev: On<Activate>, mut commands: Commands| {
        commands.trigger(OpenPathBrowser {
            purpose: PathBrowserPurpose::MusiclistCover { preview },
            mode: BrowserSelectionMode::File,
            filter: Some(BrowserFilter {
                allowed_extensions: vec![
                    "jpg".to_string(),
                    "jpeg".to_string(),
                    "png".to_string(),
                    "webp".to_string(),
                ],
            }),
        });
    })
}

pub(crate) fn on_musiclist_cover_selected(
    ev: On<BrowserSelected>,
    mut commands: Commands,
    mut previews: Query<&mut MusiclistCoverPreview>,
) {
    let BrowserSelected::File {
        purpose: PathBrowserPurpose::MusiclistCover { preview },
        path,
    } = &*ev
    else {
        return;
    };
    if let Ok(mut state) = previews.get_mut(*preview) {
        state.loading = Some(path.clone());
        commands.trigger(musiclist_cover_preview_task(*preview, path.clone()));
    }
}

pub(crate) fn load_musiclist_cover_preview(path: &str) -> anyhow::Result<Image> {
    let data = std::fs::read(path).map_err(|_| anyhow::anyhow!("failed to read selected cover preview"))?;
    let mut decoded =
        image::load_from_memory(&data).map_err(|_| anyhow::anyhow!("failed to decode selected cover preview"))?;
    let (width, height) = (decoded.width(), decoded.height());
    if width.max(height) > MUSICLIST_COVER_PREVIEW_MAX_DIMENSION {
        decoded = decoded.resize(
            MUSICLIST_COVER_PREVIEW_MAX_DIMENSION,
            MUSICLIST_COVER_PREVIEW_MAX_DIMENSION,
            image::imageops::FilterType::Lanczos3,
        );
    }
    let rgba = decoded.into_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        rgba.into_raw(),
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    ))
}

fn musiclist_cover_preview_task(preview: Entity, path: String) -> AsyncTask {
    AsyncTask::spawn(async move |_ivk| {
        let load_path = path.clone();
        let result = tokio::task::spawn_blocking(move || load_musiclist_cover_preview(&load_path))
            .await
            .map_err(anyhow::Error::from)
            .and_then(std::convert::identity);
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(mut state) = world.get_mut::<MusiclistCoverPreview>(preview) else {
                return;
            };
            if state.loading.as_ref() != Some(&path) {
                return;
            }
            state.loading = None;
            let image = match result {
                Ok(image) => image,
                Err(error) => {
                    warn!(%error, "Could not preview playlist cover");
                    let message = world.resource::<I18n>().t("musiclist-cover-read-failed");
                    world.trigger(ui_widget::controls::toast::ShowToast::warning(message));
                    return;
                }
            };
            state.displayed = Some(path);
            let rect = crate::ui::widget::pooled_card_grid::centered_square_rect(image.width(), image.height());
            let handle = world.resource_mut::<Assets<Image>>().add(image);
            let mut node = world.entity_mut(preview);
            node.remove::<PooledCardCover>().despawn_children();
            let mut image_node = node.get_mut::<ImageNode>().expect("cover preview image");
            image_node.rect = rect;
            image_node.image = handle;
        });
        Ok(cq)
    })
}
