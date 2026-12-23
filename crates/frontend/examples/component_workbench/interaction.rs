//! A synthetic composition slice; no backend, persistence or legacy theme plugin.
use super::*;
use bevy::{
    input::keyboard::KeyboardInput,
    input_focus::{FocusCause, FocusedInput, InputFocus},
    picking::hover::Hovered,
    text::EditableText,
    ui::{InteractionDisabled, Selected},
    ui_widgets::{
        Activate, ActiveDescendant, ListBox, ListItem, MenuAction, MenuButton, MenuEvent, ModalDialog,
        ModalDialogBarrier, RequestClose, ReselectListRow, ScrollArea, ValueChange,
    },
};
use ui_widget::controls::scroll::{EnhancedScroll, ScrollPlugin};

#[derive(Resource, Deserialize, Clone)]
pub(super) struct Fixture {
    lists: Vec<String>,
    devices: Vec<String>,
}
#[derive(Resource, Default)]
struct State {
    applied: Vec<usize>,
    draft: usize,
    editing: Option<usize>,
    main_query: String,
    device_query: String,
}
#[derive(Component, Clone)]
enum Action {
    Edit(usize),
    Apply,
    Cancel,
}
#[derive(Component, Default, Clone)]
struct ListRow(usize);
#[derive(Component, Default, Clone)]
struct DeviceRow(usize);
#[derive(Component, Default, Clone)]
struct Search(bool);
#[derive(Component, Default, Clone)]
struct AppliedCaption(usize);
#[derive(Component, FromTemplate, Clone)]
struct Selector {
    list: Entity,
    caption: Entity,
    empty: Entity,
}

pub(super) struct InteractionPlugin;
impl Plugin for InteractionPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(ScrollPlugin)
            .init_resource::<State>()
            .add_observer(action)
            .add_observer(bevy::ui_widgets::listbox_update_selection)
            .add_observer(choose)
            .add_observer(reselect)
            .add_observer(close)
            .add_systems(Update, (filter, labels));
        let inspect = app.world_mut().register_system(inspect);
        app.world_mut()
            .resource_mut::<RemoteMethods>()
            .insert("components/interaction", RemoteMethodSystemId::Instant(inspect));
    }
}
fn text(value: impl Into<String>, class: &'static str) -> impl Scene {
    controls::label(value.into(), class)
}
fn button(caption: &str, action: Action, name: String) -> impl Scene {
    bsn! { @ds::button(caption.to_string(),ds::ButtonKind::Secondary) Name::new(name) action }
}
fn input(device: bool) -> impl Scene {
    bsn! {
        @ds::search_input(
            if device {"搜索设备".into()} else {"搜索播放列表".into()},
            ui_widget::TextInputProps {max_characters: Some(200), ..default()},
        )
        on(input_keys) Search(device) Name::new(if device {"device-search"} else {"list-search"})
    }
}

pub(super) fn view(fixture: Fixture) -> impl Scene {
    let theme_action = controls::Action::Theme;
    let rows = fixture
        .lists
        .into_iter()
        .enumerate()
        .map(|(index, caption)| {
            bsn! {
                Node::default() ClassList::new("interaction-row") ListRow(index)
                Name::new(format!("list-row-{index}"))
                Children [
                    Node::default() ClassList::new("field row-caption") Children [
                        @text(caption,"label") -- @text("客厅音箱","small") AppliedCaption(index)
                    ]
                    -- @button("编辑",Action::Edit(index),format!("edit-{index}"))
                ]
            }
        })
        .collect::<Vec<_>>();
    bsn! {
        Root TabGroup::default() Node::default() ClassList::new("app") Name::new("probe-root")
        Children [Node::default() ClassList::new("content") Children [
            Node::default() ClassList::new("header") Children [
                @text("涟音 · 组合交互","title")
                -- @text("合成播放列表 · 搜索 / 滚动 / 弹窗 / 可搜索选择","muted")
                -- @ds::icon_button("切换主题".into(),bsn_list!{@text("◐","button-label")},ds::ButtonKind::Ghost) theme_action Name::new("theme-toggle")
            ]
            -- Node::default() ClassList::new("interaction-card") Children [
                @text("播放列表管理","card-title")
                -- @text("搜索播放列表","label") -- @input(false)
                -- Node::default() EnhancedScroll ClassList::new("list-scroll") Name::new("list-scroll") Children [{rows}]
            ]
        ]]
    }
}
fn selector(fixture: &Fixture, initial: usize) -> impl Scene {
    let rows = fixture
        .devices
        .iter()
        .enumerate()
        .map(|(index, caption)| {
            bsn! {
                ListItem Hovered::default() Node::default() ClassList::new("device-row")
                DeviceRow(index) Name::new(format!("device-{index}"))
                Children [@text(caption.clone(),"label")]
            }
        })
        .collect::<Vec<_>>();
    let caption = fixture.devices[initial].clone();
    bsn! {
        Node::default() ClassList::new("select-root")
        Selector {list:#List,caption:#Caption,empty:#Empty} ds::Popup {trigger:#Trigger,panel:#Popup}
        Children [
            #Trigger MenuButton Hovered::default() Node::default() TabIndex(0)
            ClassList::new("select") Name::new("device-trigger")
            Children [#Caption @text(caption,"label") -- @text("⌄","muted")]
            -- #Popup @ds::popup_panel_base() ClassList::new("menu search-popup") Name::new("device-popup") Children [
                @input(true)
                -- #List ListBox ScrollArea Node::default() TabIndex(1) ClassList::new("device-list")
                Name::new("device-list") Children [{rows}]
                -- #Empty @text("没有匹配的设备","muted") Node {display:{Display::None}}
            ]
        ]
    }
}
fn action(
    event: On<Activate>,
    actions: Query<&Action>,
    fixture: Res<Fixture>,
    roots: Query<Entity, With<Root>>,
    barriers: Query<(), With<ds::DismissibleModal>>,
    mut state: ResMut<State>,
    mut commands: Commands,
) {
    let Ok(action) = actions.get(event.entity) else { return };
    match *action {
        Action::Edit(index) if barriers.is_empty() => {
            let Ok(root) = roots.single() else { return };
            if state.applied.is_empty() {
                state.applied.resize(fixture.lists.len(), 0);
            }
            state.draft = state.applied[index];
            state.editing = Some(index);
            state.device_query.clear();
            let selection = selector(&fixture, state.draft);
            let title = format!("编辑：{}", fixture.lists[index]);
            let opener = event.entity;
            commands.spawn_scene(bsn! {
                ChildOf(root) ModalDialogBarrier Node::default() ClassList::new("barrier")
                ds::DismissibleModal {return_focus:opener} Name::new("interaction-barrier") GlobalZIndex(200)
                Children [ModalDialog Node::default() ClassList::new("dialog interaction-dialog") Name::new("interaction-dialog") Children [
                    @text(title,"card-title") Name::new("interaction-title")
                    -- Node::default() ScrollArea ClassList::new("dialog-scroll") Name::new("dialog-scroll") Children [
                        @text("滚动此区域，浮层应跟随控件且不被裁切。","muted")
                        -- Node::default() ClassList::new("spacer-before")
                        -- @text("输出设备","label") -- @{selection}
                        -- Node::default() ClassList::new("spacer-after")
                        -- @text("选择先保存在草稿，点击应用才生效。","muted")
                    ]
                    -- Node::default() ClassList::new("dialog-actions") Children [
                        @button("取消",Action::Cancel,"interaction-cancel".into())
                        -- @button("应用",Action::Apply,"interaction-apply".into())
                    ]
                ]]
            });
        }
        Action::Apply => {
            if let Some(index) = state.editing {
                let draft = state.draft;
                state.applied[index] = draft;
            }
            commands.trigger(RequestClose { source: event.entity });
        }
        Action::Cancel => commands.trigger(RequestClose { source: event.entity }),
        _ => (),
    }
}
fn input_keys(
    mut event: On<FocusedInput<KeyboardInput>>,
    inputs: Query<(&Search, &EditableText)>,
    parents: Query<&ChildOf>,
    selectors: Query<&Selector>,
    mut focus: ResMut<InputFocus>,
) {
    let Ok((search, input)) = inputs.get(event.event_target()) else {
        return;
    };
    if search.0 && !input.is_composing() && event.input.state.is_pressed() && event.input.key_code == KeyCode::ArrowDown
    {
        if let Some(selector) = parents
            .iter_ancestors(event.event_target())
            .find_map(|p| selectors.get(p).ok())
        {
            event.propagate(false);
            focus.set(selector.list, FocusCause::Navigated);
        }
    }
}
fn dismiss_selector(root: Entity, commands: &mut Commands) {
    commands.trigger(MenuEvent {
        source: root,
        action: MenuAction::CloseAll,
    });
    commands.trigger(MenuEvent {
        source: root,
        action: MenuAction::FocusRoot,
    });
}
fn choose(
    event: On<ValueChange<Entity>>,
    rows: Query<&DeviceRow>,
    parents: Query<&ChildOf>,
    selectors: Query<&Selector>,
    mut state: ResMut<State>,
    mut commands: Commands,
) {
    let Ok(row) = rows.get(event.value) else { return };
    let Some(root) = parents.iter_ancestors(event.value).find(|e| selectors.contains(*e)) else {
        return;
    };
    state.draft = row.0;
    dismiss_selector(root, &mut commands);
}
fn reselect(event: On<ReselectListRow>, parents: Query<&ChildOf>, selectors: Query<&Selector>, mut commands: Commands) {
    if let Some(root) = parents.iter_ancestors(event.row).find(|e| selectors.contains(*e)) {
        dismiss_selector(root, &mut commands);
    }
}
fn filter(
    inputs: Query<(&Search, &EditableText)>,
    fixture: Res<Fixture>,
    mut state: ResMut<State>,
    mut rows: Query<(Entity, Option<&ListRow>, Option<&DeviceRow>, &mut Node)>,
    selectors: Query<&Selector>,
    mut scroll: Query<&mut ScrollPosition>,
    mut commands: Commands,
) {
    for (kind, input) in &inputs {
        let value = input.value().to_string();
        let old = if kind.0 { &state.device_query } else { &state.main_query };
        if *old == value {
            continue;
        }
        if kind.0 {
            state.device_query = value.clone();
        } else {
            state.main_query = value.clone();
        }
        let mut count = 0;
        for (entity, list, device, mut node) in &mut rows {
            let caption = if kind.0 {
                device.map(|r| &fixture.devices[r.0])
            } else {
                list.map(|r| &fixture.lists[r.0])
            };
            let Some(caption) = caption else { continue };
            let show = caption.contains(&value);
            node.display = if show { Display::Flex } else { Display::None };
            if show {
                count += 1;
                commands.entity(entity).remove::<InteractionDisabled>();
            } else {
                commands.entity(entity).insert(InteractionDisabled);
            }
        }
        if kind.0 {
            for selector in &selectors {
                if let Ok((_, _, _, mut node)) = rows.get_mut(selector.empty) {
                    node.display = if count == 0 { Display::Flex } else { Display::None };
                }
                if let Ok(mut position) = scroll.get_mut(selector.list) {
                    position.y = 0.0;
                }
                commands.entity(selector.list).insert(ActiveDescendant::default());
            }
        }
    }
}
fn labels(
    fixture: Res<Fixture>,
    state: Res<State>,
    selectors: Query<&Selector>,
    mut texts: Query<(Entity, &mut Text, Option<&AppliedCaption>)>,
    mut rows: Query<(Entity, &DeviceRow, Has<Selected>, &mut ClassList)>,
    active: Query<Ref<ActiveDescendant>>,
    mut commands: Commands,
) {
    if !state.is_changed() && !active.iter().any(|a| a.is_changed()) {
        return;
    }
    for (entity, mut text, caption) in &mut texts {
        let next = if let Some(caption) = caption {
            Some(fixture.devices[state.applied.get(caption.0).copied().unwrap_or(0)].as_str())
        } else if selectors.iter().any(|s| s.caption == entity) {
            Some(fixture.devices[state.draft].as_str())
        } else {
            None
        };
        if let Some(next) = next {
            if text.0 != next {
                text.0 = next.to_string();
            }
        }
    }
    for (entity, row, selected, mut classes) in &mut rows {
        if selected != (row.0 == state.draft) {
            if row.0 == state.draft {
                commands.entity(entity).insert(Selected);
            } else {
                commands.entity(entity).remove::<Selected>();
            }
        }
        let highlighted = active.iter().any(|a| a.0 == Some(entity));
        for (class, enabled) in [("is-active", highlighted), ("is-selected", row.0 == state.draft)] {
            if enabled && !classes.contains(class) {
                classes.add(class);
            }
            if !enabled && classes.contains(class) {
                classes.remove(class);
            }
        }
    }
}
fn close(
    event: On<RequestClose>,
    parents: Query<&ChildOf>,
    owners: Query<&ds::DismissibleModal>,
    mut state: ResMut<State>,
) {
    if owners.contains(event.source) || parents.iter_ancestors(event.source).any(|e| owners.contains(e)) {
        state.editing = None;
    }
}
fn inspect(_: In<Option<Value>>, world: &mut World) -> BrpResult {
    let s = world.resource::<State>();
    let state = json!({"applied":s.applied,"draft":s.draft,"editing":s.editing,"mainQuery":s.main_query,"deviceQuery":s.device_query});
    let focus = world.resource::<InputFocus>().get().map(Entity::to_bits);
    let inputs = world
        .query::<(&Name, &EditableText)>()
        .iter(world)
        .map(|(n, t)| json!({"name":n.as_str(),"value":t.value().to_string(),"composing":t.is_composing()}))
        .collect::<Vec<_>>();
    let nodes = world.query::<(Entity,&Name,&Node,&ComputedNode,&UiGlobalTransform,Option<&Visibility>,Option<&ScrollPosition>,Option<&ActiveDescendant>)>().iter(world)
        .map(|(e,n,node,c,t,v,s,a)|json!({"entity":e.to_bits(),"name":n.as_str(),"display":node.display!=Display::None,"size":c.size().to_array(),"center":t.translation.to_array(),"visible":v.is_none_or(|v|*v!=Visibility::Hidden),"scroll":s.map(|s|s.y),"active":a.and_then(|a|a.0).map(Entity::to_bits)})).collect::<Vec<_>>();
    Ok(json!({"state":state,"focus":focus,"inputs":inputs,"nodes":nodes}))
}
