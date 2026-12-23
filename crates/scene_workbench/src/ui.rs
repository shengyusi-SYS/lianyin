use super::*;
use ui_widget::{NeedBuild, NeedRebind, PooledListBundle, PooledListItem};

pub(super) fn setup(world: &mut World, target: Handle<Image>) -> Result<()> {
    let effects = world.resource::<WorkbenchState>().effects;
    let style = world.resource::<Sheets>().dark.clone();
    let root = world
        .spawn((
            Root,
            Node::default(),
            Styled::new(style),
            ClassList::new(if effects { "ly-root effects-root" } else { "ly-root" }),
            Name::new("design-root"),
        ))
        .id();
    let d = world.resource::<Design>();
    let title = d.fixture.title.clone();
    let description = d.fixture.description.clone();
    let track = format!("{} · {}", d.fixture.track_title, d.fixture.artist);
    let volume = d.fixture.volume;
    let count = d.fixture.rows.len();
    let height = d.tokens.list.row_height;
    let gap = d.tokens.list.gap;
    let icon_path = format!("preview://workbench-assets/design-system/{}", d.fixture.icon);
    world.spawn_scene(bsn! {
        Node::default() ClassList::new("ly-header") ChildOf(root)
        Children [ Text(title) ClassList::new("ly-title") -- @ds::label(description,true) ]
    })?;
    world.spawn_scene(bsn! {
        Node::default() ClassList::new("ly-toolbar") ChildOf(root)
        Children [
            @ds::button("切换主题".into(),ds::ButtonKind::Secondary) Action("theme") Name::new("design-theme")
            -- @ds::button("切换材质".into(),ds::ButtonKind::Secondary) Action("material") Name::new("design-material")
            -- @ds::button("切换预览内容".into(),ds::ButtonKind::Secondary) Action("preview") Name::new("effect-preview")
            -- @ds::button("预览文字显隐".into(),ds::ButtonKind::Secondary) Action("words") Name::new("effect-words")
        ]
    })?;
    if effects {
        effects_stage(world, root, target, volume)?;
        effects::setup(world, root)?;
    } else {
        let columns = world
            .spawn((
                Node::default(),
                ClassList::new("ly-columns"),
                bevy::ui_widgets::ScrollArea,
                ChildOf(root),
            ))
            .id();
        let stage = world
            .spawn((
                Node::default(),
                ClassList::new("ly-stage"),
                stage::Anchor,
                ChildOf(columns),
            ))
            .id();
        world.spawn((
            Node {
                position_type: PositionType::Absolute,
                width: percent(100),
                height: percent(100),
                ..default()
            },
            ImageNode::new(target),
            stage::StageImage,
            ZIndex(-1),
            Pickable::IGNORE,
            ChildOf(stage),
            Name::new("design-scene-image"),
        ));
        world.spawn((
            Node {
                flex_grow: 1.0,
                min_height: px(250),
                ..default()
            },
            Name::new("design-stage-anchor"),
            ChildOf(stage),
            Pickable::IGNORE,
        ));
        world.spawn_scene(bsn! {
            @ds::panel(bsn_list! {
                @ds::label(track,false)
                -- @ds::transport(["上一首".into(),"播放".into(),"下一首".into()])
                -- @ds::label("音量".into(),false) VolumeLabel
                -- @ds::slider(volume,0.0,100.0) Name::new("design-volume")
            },SurfaceKind::Plain)
            Panel ChildOf(stage) Name::new("design-panel")
        })?;
        let sidebar=world.spawn_scene(bsn! {
        Node::default() ClassList::new("ly-panel ly-sidebar") ChildOf(columns)
        Children [ @ds::label("播放列表 · 200 首".into(),false) -- @ds::label("固定 48px 行高 / 4px 间隔".into(),true) ]
    })?.id();
        world.spawn((
            Node {
                height: px(360),
                min_height: px(0),
                overflow: Overflow::scroll_y(),
                ..default()
            },
            ClassList::new("ly-list"),
            PooledListBundle::new(count, height, gap),
            bevy::ui_widgets::ScrollArea,
            Name::new("design-list"),
            ChildOf(sidebar),
        ));
    }
    world.spawn_scene(bsn! {@ds::label("".into(),true) Status ChildOf(root) Name::new("design-status")})?;
    let toggles: Vec<_> = world
        .query::<(Entity, &TransportAction)>()
        .iter(world)
        .filter_map(|(e, a)| (a.0 == TransportKind::Toggle).then_some(e))
        .collect();
    let icon = ui_widget::icon::load(world.resource::<AssetServer>().load_builder(), icon_path);
    let color = theme_color(world.resource::<Design>(), false, "--ly-on-accent");
    for toggle in toggles {
        world.entity_mut(toggle).insert(Name::new("design-play"));
        let icon = world
            .spawn((
                UiSvg(icon.clone()),
                SvgColor(color),
                PlayIcon,
                Node {
                    width: px(18),
                    height: px(18),
                    ..default()
                },
                Pickable::IGNORE,
            ))
            .id();
        world.entity_mut(toggle).insert_children(0, &[icon]);
    }
    Ok(())
}

// This consumer layout only exposes the scene for inspection; it is not a
// proposal for the production player's controls, queue, or device panels.
fn effects_stage(world: &mut World, root: Entity, target: Handle<Image>, volume: f32) -> Result<()> {
    let stage = world
        .spawn((
            Node::default(),
            ClassList::new("effects-stage"),
            stage::Anchor,
            ChildOf(root),
        ))
        .id();
    world.spawn((
        Node {
            position_type: PositionType::Absolute,
            width: percent(100),
            height: percent(100),
            ..default()
        },
        ImageNode::new(target),
        stage::StageImage,
        ZIndex(-1),
        Pickable::IGNORE,
        ChildOf(stage),
        Name::new("design-scene-image"),
    ));
    world.spawn_scene(bsn! {
        @ds::panel(bsn_list! {
            @ds::transport(["上一首".into(), "播放".into(), "下一首".into()])
            -- Node::default() ClassList::new("effects-volume")
            Children [
                @ds::label("音量".into(),false) VolumeLabel
                -- @ds::slider(volume,0.0,100.0) Name::new("design-volume")
            ]
        }, SurfaceKind::Glass)
        ClassList::new("ly-panel ly-glass effects-dock") Panel ChildOf(stage) Name::new("design-panel")
    })?;
    Ok(())
}
pub(super) fn build_slots(mut commands: Commands, slots: Query<Entity, With<NeedBuild>>) {
    for entity in &slots {
        commands
            .entity(entity)
            .insert(ClassList::new("ly-list-row"))
            .with_child((Text::new(""), ClassList::new("ly-label"), Pickable::IGNORE))
            .remove::<NeedBuild>();
    }
}
pub(super) fn bind_slots(
    mut commands: Commands,
    design: Res<Design>,
    slots: Query<(Entity, &NeedRebind, &Children), With<PooledListItem>>,
    mut texts: Query<&mut Text>,
) {
    for (entity, rebind, children) in &slots {
        if let Some(row) = design.fixture.rows.get(rebind.target_index) {
            for child in children.iter() {
                if let Ok(mut text) = texts.get_mut(child) {
                    text.0 = row.title.clone();
                }
            }
        }
        commands.entity(entity).remove::<NeedRebind>();
    }
}
