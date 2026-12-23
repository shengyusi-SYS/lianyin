//! Preview-only controls. Production will project the same preferences from
//! FrontendSettings; this tool neither reads nor writes application settings.
use super::*;
use bevy::{
    input_focus::tab_navigation::TabIndex,
    picking::hover::Hovered,
    ui::{Checked, InteractionDisabled, LayoutConfig},
    ui_widgets::{Checkbox, SliderPrecision, SliderStep, ValueChange},
};

pub(super) use lianyin_player_scene::Effects as Settings;

pub(super) struct EffectsPlugin;
impl Plugin for EffectsPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, sync.after(stage::animate));
    }
}

#[derive(Component, Clone, Copy, Default)]
pub(super) enum Control {
    #[default]
    Dynamic,
    Adaptive,
    Fps,
    Scale,
}
#[derive(Component, Clone, Default)]
struct ValueLabel(Control);
#[derive(Component, Clone, Default)]
struct SettingsPanel;

pub(super) fn setup(world: &mut World, root: Entity) -> Result<()> {
    world.spawn_scene(bsn! {
        @ds::button("特效设置".into(), ds::ButtonKind::Secondary)
        ClassList::new("button soft effects-settings-button")
        ChildOf(root) Name::new("effect-settings") on(toggle_panel)
    })?;
    world.spawn_scene(bsn! {
        Node::default()
        ClassList::new("ly-panel effects-settings")
        SettingsPanel ChildOf(root) Name::new("effect-settings-panel")
        Children [
            @ds::label("特效设置".into(), false)
            -- @toggle("动态海面", Control::Dynamic, "effect-dynamic")
            -- @toggle("自适应特效帧率", Control::Adaptive, "effect-adaptive")
            -- @ds::label("跟随全局帧率，保持运动速度不变".into(), true)
            -- Node::default() ClassList::new("effects-setting-field")
            Children [
                @ds::label("特效帧率：跟随全局".into(), false) ValueLabel(Control::Fps)
                -- @ds::slider(45.0, 1.0, 120.0)
                Control::Fps SliderStep(1.0) SliderPrecision(0) InteractionDisabled
                Name::new("effect-fps") on(slider_change)
            ]
            -- Node::default() ClassList::new("effects-setting-field")
            Children [
                @ds::label("特效分辨率：50%".into(), false) ValueLabel(Control::Scale)
                -- @ds::slider(50.0, 10.0, 100.0)
                Control::Scale SliderStep(5.0) SliderPrecision(0)
                Name::new("effect-scale") on(slider_change)
            ]
            -- @ds::label("分辨率仅影响环境与倒影；封面、正文和控件保持清晰".into(), true)
        ]
    })?;
    Ok(())
}

fn toggle(caption: &'static str, control: Control, name: &'static str) -> impl Scene {
    bsn! {
        Node::default() ClassList::new("effects-setting-row")
        Children [
            @ds::label(caption.into(), false)
            -- Checkbox Checked Hovered::default() TabIndex(0) Node::default()
            LayoutConfig { use_rounding: false }
            ClassList::new("effects-switch") control Name::new(name) on(toggle_change)
            Children [Node::default() ClassList::new("effects-switch-thumb") Pickable::IGNORE]
        ]
    }
}
fn toggle_panel(_: On<Activate>, mut panels: Query<&mut ClassList, With<SettingsPanel>>) {
    for mut classes in &mut panels {
        if classes.contains("is-open") {
            classes.remove("is-open");
        } else {
            classes.add("is-open");
        }
    }
}
fn toggle_change(event: On<ValueChange<bool>>, controls: Query<&Control>, mut settings: ResMut<Settings>) {
    match controls.get(event.source) {
        Ok(Control::Dynamic) => settings.dynamic = event.value,
        Ok(Control::Adaptive) => settings.adaptive = event.value,
        _ => {}
    }
}
fn slider_change(event: On<ValueChange<f32>>, controls: Query<&Control>, mut settings: ResMut<Settings>) {
    match controls.get(event.source) {
        Ok(Control::Fps) if !settings.adaptive => settings.manual_fps = event.value.round().clamp(1.0, 120.0),
        Ok(Control::Scale) => settings.render_scale = event.value.round().clamp(10.0, 100.0) / 100.0,
        _ => {}
    }
}
fn sync(
    mut commands: Commands,
    settings: Res<Settings>,
    controls: Query<(Entity, &Control, Has<Checked>, Has<InteractionDisabled>)>,
    mut labels: Query<(&ValueLabel, &mut Text)>,
) {
    for (entity, control, checked, disabled) in &controls {
        let next = match control {
            Control::Dynamic => Some(settings.dynamic),
            Control::Adaptive => Some(settings.adaptive),
            _ => None,
        };
        if let Some(next) = next {
            if next != checked {
                if next {
                    commands.entity(entity).insert(Checked);
                } else {
                    commands.entity(entity).remove::<Checked>();
                }
            }
        } else if matches!(control, Control::Fps) && disabled != settings.adaptive {
            if settings.adaptive {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
    for (label, mut text) in &mut labels {
        let next = match label.0 {
            Control::Fps => {
                if settings.adaptive {
                    "特效帧率：跟随全局".into()
                } else {
                    format!("特效帧率：{:.0} FPS（上限）", settings.manual_fps)
                }
            }
            Control::Scale => format!("特效分辨率：{:.0}%", settings.render_scale * 100.0),
            _ => continue,
        };
        if text.0 != next {
            text.0 = next;
        }
    }
}
