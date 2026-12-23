//! Shared actions belong to the shell, while the queue owns its own filter.
//! Only pages with floating tools need a leading inset on their scroll body.
use super::*;
use crate::ui::view::home::search_dialog;
use bevy::curve::{Curve, easing::CubicOutCurve};
use ui_widget::design_system as ds;

#[derive(Component)]
pub(crate) struct ShellScrollStart;

#[derive(Component)]
#[require(bevy::ui::OverrideClip)]
pub(crate) struct QueueToolbar {
    pub search: Entity,
    pub more: Entity,
}

#[derive(Component)]
pub(super) struct Toolbar {
    search: Entity,
    settings: Entity,
}

/// All glass panes share the backdrop captured just before the first pane.
/// Keep the scrolling content below both toolbars, including the route-owned one.
pub(crate) fn floating_toolbar() -> impl Bundle {
    (
        ZIndex(10),
        Pickable::IGNORE,
        Node {
            position_type: PositionType::Absolute,
            justify_content: JustifyContent::End,
            align_items: AlignItems::Center,
            ..default()
        },
    )
}

pub(super) fn mount(
    world: &mut World,
    frame: Entity,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
    i18n: &crate::i18n::I18n,
) {
    let search = world
        .spawn(search_dialog::trigger(icons, i18n.t("home-search-placeholder")))
        .id();
    let settings = world
        .spawn((
            Name::new("nav-settings"),
            ds::icon_button_root(i18n.t("nav-settings"), ButtonKind::Ghost),
            ShellGlassPane::Navigation,
            Node::default(),
            PageLink::push(page_location(R_SETTINGS, PageArgs::new())),
            children![ds::button_icon(icons.settings())],
        ))
        .id();
    world
        .spawn((
            Name::new("shell-toolbar"),
            Toolbar { search, settings },
            ChildOf(frame),
            ClassList::new("shell-toolbar"),
            floating_toolbar(),
        ))
        .add_children(&[search, settings]);
}

pub(super) fn layout_insets(metrics: Res<ShellToolbarMetrics>, mut pages: Query<(Ref<ShellScrollStart>, &mut Node)>) {
    for (start, mut node) in &mut pages {
        if (metrics.is_changed() || start.is_added()) && node.padding.top != px(metrics.reserve()) {
            node.padding.top = px(metrics.reserve());
        }
    }
}

pub(super) fn project(
    metrics: Res<ShellToolbarMetrics>,
    navigation: Res<PageNavigationState>,
    motion: Res<ShellMotion>,
    scrub: Res<navigation_scrub::ShellScrub>,
    queue: Query<(Entity, Ref<QueueToolbar>, &Children)>,
    disabled: Query<Has<bevy::ui::InteractionDisabled>>,
    mut commands: Commands,
    bars: Query<(Entity, Ref<Toolbar>)>,
    mut hints: Query<&mut TextColor, With<search_dialog::SearchHint>>,
    mut nodes: Query<&mut Node>,
    mut transforms: Query<&mut UiTransform>,
) {
    let Ok((entity, bar)) = bars.single() else { return };
    if !navigation.is_changed()
        && !metrics.is_changed()
        && !bar.is_added()
        && !motion.is_changed()
        && !scrub.is_changed()
        && !queue.iter().any(|(_, bar, ..)| bar.is_added())
    {
        return;
    }
    let route = navigation
        .current()
        .map(|page| page.route_id.as_str())
        .unwrap_or_default();
    let slot = navigation_motion::toolbar_slot(route);
    let moving = motion.is_active() || scrub.is_moving();
    let offset = |index| {
        scrub
            .toolbar_offset(index)
            .or_else(|| motion.toolbar_offset(index))
            .unwrap_or(if slot == Some(index) { 0. } else { 1. })
    };
    let share = |x: f32| (1. - x.abs()).max(0.);
    let queue_x = offset(2);
    let queue_share = share(queue_x);
    let search_share = (share(offset(0)) + share(offset(1))).min(1.);
    let settings_amount = (search_share + share(offset(3)) - queue_share).clamp(0., 1.);
    let hint_alpha = ((search_share - 0.7) / 0.3).clamp(0., 1.);
    for mut color in &mut hints {
        if color.0.alpha() != hint_alpha {
            color.0.set_alpha(hint_alpha);
        }
    }

    let gutter = if metrics.width < 768. {
        ViewportSize::Compact
    } else {
        ViewportSize::Medium
    };
    let inset = ordinary_page_inset(metrics.width, gutter);
    let gap = (metrics.width * 0.015).clamp(8., 12.);
    let place = |node: &mut Node| {
        node.top = px(metrics.offset);
        node.column_gap = px(gap);
        node.height = px(metrics.height);
    };
    // Cancel the page translation inside the safe-area frame. The queue owns
    // its filter and menu; their lifetime and input still follow the route.
    for (root, toolbar, children) in &queue {
        if (metrics.is_changed() || toolbar.is_added())
            && let Ok(mut node) = nodes.get_mut(root)
        {
            place(&mut node);
            // Translation is relative to page width, including the gutters.
            node.padding = UiRect::horizontal(px(inset));
        }
        let reveal = (queue_share - search_share).max(0.);
        let show = queue_share > 0. && queue_share >= search_share;
        // Keep the route in charge of visibility. Hiding the toolbar would
        // blur its text field even when the user drags back and cancels.
        if let Ok(mut transform) = transforms.get_mut(root) {
            transform.set_if_neq(if show {
                UiTransform::from_xy(percent(-100. * queue_x), px(0))
            } else {
                UiTransform::from_scale(Vec2::ZERO)
            });
        }
        if !show {
            continue;
        }
        for child in children.iter() {
            let (amount, dy) = if child == toolbar.search {
                // Match the collapsing global search lens at the hand-off.
                ((2. * queue_share).min(1.), 0.)
            } else if child == toolbar.more {
                ((2. * queue_share - 1.).max(0.), 0.)
            } else {
                (reveal, (queue_share - 1.) * 14.)
            };
            if let Ok(mut transform) = transforms.get_mut(child) {
                let mut next = UiTransform::from_xy(px(0), px(dy));
                next.scale = Vec2::splat(CubicOutCurve.sample_clamped(amount.sqrt()));
                transform.set_if_neq(next);
            }
        }
    }
    let show = settings_amount > 0.;
    let Ok(mut node) = nodes.get_mut(entity) else { return };
    let mut desired = node.clone();
    desired.display = if show { Display::Flex } else { Display::None };
    place(&mut desired);
    desired.left = px(inset);
    desired.right = px(inset);
    node.set_if_neq(desired);
    let full_width = (metrics.width - 2. * inset - metrics.height - gap).clamp(metrics.height, 432.);
    for (target, amount) in [(bar.search, search_share), (bar.settings, settings_amount)] {
        if disabled.get(target).is_ok_and(|state| state != moving) {
            if moving {
                commands.entity(target).insert(bevy::ui::InteractionDisabled);
            } else {
                commands.entity(target).remove::<bevy::ui::InteractionDisabled>();
            }
        }
        let Ok(mut node) = nodes.get_mut(target) else { continue };
        let mut desired = node.clone();
        desired.display = if amount > 0. { Display::Flex } else { Display::None };
        desired.width = px(if target == bar.search {
            let inset = 16f32.lerp((metrics.height - 20.) * 0.5, 1. - settings_amount);
            desired.padding = UiRect::horizontal(px(inset));
            metrics.height.lerp(full_width, settings_amount.min(amount * 2.))
        } else {
            metrics.height
        });
        desired.height = px(metrics.height);
        node.set_if_neq(desired);
        if let Ok(mut transform) = transforms.get_mut(target) {
            let factor = if target == bar.search {
                (amount * 2.).min(1.)
            } else {
                amount
            };
            transform.set_if_neq(UiTransform::from_scale(Vec2::splat(
                CubicOutCurve.sample_clamped(factor.sqrt()),
            )));
        }
    }
}
