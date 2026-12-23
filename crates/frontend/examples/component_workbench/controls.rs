//! Fixture composition. Reusable behavior and constructors live in ui_widget.
use super::*;
use bevy::ui_widgets::{Activate, ModalDialogBarrier, RequestClose};

pub(super) struct ControlsPlugin;
impl Plugin for ControlsPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(choose)
            .add_observer(activate)
            .add_systems(Update, labels);
    }
}

#[derive(Component, Clone, Copy)]
pub(super) enum Action {
    Theme,
    Apply(usize),
    Confirm(usize),
    Close,
}
#[derive(Component, Default, Clone, Copy)]
pub(super) struct PanelId(pub usize);
#[derive(Component, FromTemplate, Clone)]
pub(super) struct Choice {
    pub index: usize,
    label: Entity,
}
#[derive(Component, Default, Clone)]
struct OptionItem(usize);
#[derive(Component, Default, Clone)]
struct Metric(usize, bool);

pub(super) fn label(value: String, class: &'static str) -> impl Scene {
    bsn! { Text(value) ClassList::new(class) Pickable::IGNORE }
}
pub(super) fn button(value: String, action: Action, name: String, soft: bool) -> impl Scene {
    let kind = if soft {
        ds::ButtonKind::Secondary
    } else {
        ds::ButtonKind::Primary
    };
    bsn! { @ds::button(value,kind) Name::new(name) action }
}

fn choice(p: Panel, id: usize) -> impl Scene {
    let options = p
        .options
        .iter()
        .enumerate()
        .map(|(index, caption)| {
            let name = format!("{}-option-{index}", p.id);
            let caption = caption.clone();
            bsn! {
                @ds::menu_item(bsn_list! {@label(caption,"label")}) OptionItem(index) Name::new(name)
            }
        })
        .collect::<Vec<_>>();
    let trigger_name = format!("{}-select", p.id);
    let popup_name = format!("{}-popup", p.id);
    let caption = p.options[0].clone();
    bsn! {
        #Choice Node::default() ClassList::new("select-root") PanelId(id)
        Choice {index:0,label:#Label} ds::Popup {trigger:#Trigger,panel:#Popup}
        Children [
            #Trigger bevy::ui_widgets::MenuButton bevy::picking::hover::Hovered::default() Node::default() TabIndex(0)
            Name::new(trigger_name) ClassList::new("select")
            Children [
                #Label @label(caption, "label")
                --
                @label("⌄".into(), "muted")
            ]
            --
            #Popup @ds::popup_panel(options) Name::new(popup_name)
        ]
    }
}
fn slider(p: Panel, id: usize) -> impl Scene {
    bsn! { @ds::slider(p.value,0.0,100.0) PanelId(id) Name::new(format!("{}-slider",p.id)) }
}

pub(super) fn settings_panel(p: Panel, id: usize) -> impl Scene {
    let name = format!("{}-card", p.id);
    let title = label(p.title.clone(), "card-title");
    let description = label(p.description.clone(), "muted");
    let field_label = label(p.choice.clone(), "label field-label");
    let selection = choice(p.clone(), id);
    let slider_label = label(p.slider.clone(), "label");
    let value_label = label(format!("{}%", p.value), "muted");
    let slider = slider(p.clone(), id);
    let apply = button(p.action, Action::Apply(id), format!("{}-apply", p.id), false);
    bsn! {
        Node::default() Name::new(name) ClassList::new("card")
        Children [
            Node::default() ClassList::new("field") Children [@{title} -- @{description}]
            --
            Node::default() ClassList::new("field") Children [@{field_label} -- @{selection}]
            --
            Node::default() ClassList::new("field")
            Children [
                Node::default() ClassList::new("between")
                Children [@{slider_label} -- @{value_label} Metric(id,false)]
                --
                @{slider}
            ]
            --
            Node::default() ClassList::new("between")
            Children [@label("已应用 0 次".into(),"small") Metric(id,true) -- @{apply}]
        ]
    }
}

fn choose(
    event: On<Activate>,
    items: Query<&OptionItem>,
    parents: Query<&ChildOf>,
    mut choices: Query<(&mut Choice, &PanelId)>,
    design: Res<Panels>,
    mut texts: Query<&mut Text>,
) {
    let Ok(item) = items.get(event.entity) else { return };
    let Some(owner) = parents.iter_ancestors(event.entity).find(|e| choices.contains(*e)) else {
        return;
    };
    let Ok((mut choice, id)) = choices.get_mut(owner) else {
        return;
    };
    if choice.index != item.0 {
        choice.index = item.0;
    }
    if let Ok(mut text) = texts.get_mut(choice.label) {
        let next = &design.0[id.0].options[item.0];
        if text.0 != *next {
            text.0.clone_from(next);
        }
    }
}
fn activate(
    event: On<Activate>,
    actions: Query<&Action>,
    roots: Query<Entity, With<Root>>,
    mut state: ResMut<ProbeState>,
    panels: Res<Panels>,
    choices: Query<(&Choice, &PanelId)>,
    sliders: Query<(&SliderValue, &PanelId), With<ds::DesignSlider>>,
    barriers: Query<(), With<ModalDialogBarrier>>,
    mut commands: Commands,
) {
    let Ok(action) = actions.get(event.entity) else { return };
    match *action {
        Action::Theme => state.light = !state.light,
        Action::Apply(id) if barriers.is_empty() => {
            let Ok(root) = roots.single() else { return };
            let p = &panels.0[id];
            let index = choices
                .iter()
                .find(|(_, p)| p.0 == id)
                .map(|(c, _)| c.index)
                .unwrap_or(0);
            let value = sliders
                .iter()
                .find(|(_, p)| p.0 == id)
                .map(|(v, _)| v.0)
                .unwrap_or(p.value);
            let opener = event.entity;
            commands.spawn_scene(bsn! {
                @ds::modal("probe".into(),opener,bsn_list! {
                    Node::default() ClassList::new("field") Children [
                        @label("确认更改".into(),"card-title")
                        -- @label(format!("{}：{}，{value:.0}%",p.title,p.options[index]),"muted")
                    ]
                    -- Node::default() ClassList::new("dialog-actions") Children [
                        @button("取消".into(),Action::Close,"dialog-cancel".into(),true)
                        -- @button("确认".into(),Action::Confirm(id),"dialog-confirm".into(),false)
                    ]
                }) ChildOf(root)
            });
        }

        Action::Confirm(id) => {
            state.saved[id] += 1;
            commands.trigger(RequestClose { source: event.entity });
        }
        Action::Close => commands.trigger(RequestClose { source: event.entity }),
        _ => (),
    }
}
fn labels(
    state: Res<ProbeState>,
    sliders: Query<(&SliderValue, &PanelId), With<ds::DesignSlider>>,
    mut texts: Query<(&Metric, &mut Text)>,
) {
    for (metric, mut text) in &mut texts {
        let next = if metric.1 {
            format!("已应用 {} 次", state.saved[metric.0])
        } else {
            let Some((value, _)) = sliders.iter().find(|(_, id)| id.0 == metric.0) else {
                continue;
            };
            format!("{:.0}%", value.0)
        };
        if text.0 != next {
            text.0 = next;
        }
    }
}
