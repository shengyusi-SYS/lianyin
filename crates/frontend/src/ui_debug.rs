//! Opt-in development BRP bridge using the same input message fan-out as winit.

use std::{io::Cursor, net::Ipv4Addr};

use bevy::{
    diagnostic::FrameCount,
    prelude::*,
    remote::{BrpError, BrpResult, RemotePlugin, http::RemoteHttpPlugin},
    render::view::window::screenshot::{Screenshot, ScreenshotCaptured},
    window::{PrimaryWindow, WindowEvent},
};
use serde_json::{Value, json};

/// Exposes BRP on localhost and keeps the development window processing requests.
/// `LIANYIN_UI_DEBUG_PORT` can override port 15702 when another debug device uses it.
pub struct UiDebugPlugin;

/// Opt-in scheduling measurements may use Reactive while keeping BRP available.
/// Such hosts must retain a periodic tick so HTTP requests can be processed.
#[derive(Resource)]
pub(crate) struct UiDebugReactive;

impl Plugin for UiDebugPlugin {
    fn build(&self, app: &mut App) {
        let remote = RemotePlugin::default()
            .with_method_main("lianyin/ui_snapshot", snapshot)
            .with_method_main("lianyin/input", input)
            .with_method_main("lianyin/resize", resize)
            .with_method_main("lianyin/exit", exit)
            .with_method_main("lianyin/capture", capture)
            .with_method_main("lianyin/capture_status", capture_status);
        #[cfg(target_os = "ios")]
        let remote = remote.with_method_main("lianyin/ios_network_permission", ios_network_permission);
        let port = std::env::var("LIANYIN_UI_DEBUG_PORT")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .filter(|port| *port != 0)
            .unwrap_or(15702);
        app.init_resource::<Capture>()
            .add_plugins((
                remote,
                RemoteHttpPlugin::default()
                    .with_address(Ipv4Addr::LOCALHOST)
                    .with_port(port),
            ))
            .add_systems(Last, keep_debug_window_running);
        #[cfg(target_os = "ios")]
        app.init_resource::<IosNetworkPermissionProbe>();
    }
}

#[cfg(target_os = "ios")]
#[derive(Resource, Default)]
struct IosNetworkPermissionProbe {
    pending: bool,
    result: Option<lianyin_share::structs::bootstrap::SetupPlatformPermissionStatus>,
}

/// Development-only observation of the same native operation used by setup.
/// Does not edit setup records, pairing or application sharing permissions.
#[cfg(target_os = "ios")]
fn ios_network_permission(params: In<Option<Value>>, world: &mut World) -> BrpResult {
    let start = params
        .0
        .as_ref()
        .and_then(|v| v.get("request"))
        .and_then(Value::as_bool)
        == Some(true);
    let mut state = world.resource_mut::<IosNetworkPermissionProbe>();
    if start && !state.pending {
        state.pending = true;
        state.result = None;
        world.trigger(crate::plugin::AsyncTask::spawn(|_ivk| async {
            let result = crate::ui::view::setup::ios_permissions::request(
                lianyin_share::structs::bootstrap::SetupPermissionKind::LocalNetwork,
            )
            .await;
            let mut queue = bevy::ecs::world::CommandQueue::default();
            queue.push(move |world: &mut World| {
                let mut state = world.resource_mut::<IosNetworkPermissionProbe>();
                state.pending = false;
                state.result = Some(result);
            });
            Ok(queue)
        }));
    }
    let state = world.resource::<IosNetworkPermissionProbe>();
    Ok(json!({"pending": state.pending, "result": state.result}))
}

fn resize(params: In<Option<Value>>, world: &mut World) -> BrpResult {
    let (width, height) = params
        .0
        .as_ref()
        .and_then(|params| Some((params.get("width")?.as_f64()?, params.get("height")?.as_f64()?)))
        .filter(|(width, height)| width.is_finite() && height.is_finite() && *width > 0. && *height > 0.)
        .ok_or_else(|| BrpError {
            code: -32602,
            message: "Expected positive width and height".into(),
            data: None,
        })?;
    let mut query = world.query_filtered::<&mut Window, With<PrimaryWindow>>();
    let mut window = query.single_mut(world).map_err(|error| BrpError {
        code: -32603,
        message: error.to_string(),
        data: None,
    })?;
    window.resolution.set(width as f32, height as f32);
    Ok(json!({"width": width, "height": height}))
}

fn exit(_: In<Option<Value>>, world: &mut World) -> BrpResult {
    world.write_message(AppExit::Success);
    Ok(json!({"accepted": true}))
}

fn input(params: In<Option<Value>>, world: &mut World) -> BrpResult {
    let event: WindowEvent = serde_json::from_value(params.0.unwrap_or(Value::Null)).map_err(|error| BrpError {
        code: -32602,
        message: error.to_string(),
        data: None,
    })?;
    // Like WinitAppRunnerState::send_events: picking consumes WindowEvent while
    // InputPlugin and text controls consume the individual typed messages.
    match &event {
        WindowEvent::CursorMoved(value) => {
            world.write_message(value.clone());
        }
        WindowEvent::MouseButtonInput(value) => {
            world.write_message(*value);
        }
        WindowEvent::MouseWheel(value) => {
            world.write_message(*value);
        }
        WindowEvent::TouchInput(value) => {
            world.write_message(*value);
        }
        WindowEvent::KeyboardInput(value) => {
            world.write_message(value.clone());
        }
        WindowEvent::Ime(value) => {
            world.write_message(value.clone());
        }
        _ => {
            return Err(BrpError {
                code: -32602,
                message: "Expected cursor, mouse, touch, keyboard or IME input".into(),
                data: None,
            });
        }
    }
    world.write_message(event);
    Ok(json!({"accepted": true}))
}

fn keep_debug_window_running(mut settings: ResMut<bevy_winit::WinitSettings>, reactive: Option<Res<UiDebugReactive>>) {
    if reactive.is_some() {
        return;
    }
    // BRP's HTTP thread does not wake a reactive winit loop. Only this opt-in mode
    // overrides the production power policy; no business systems are replaced.
    if settings.focused_mode != bevy_winit::UpdateMode::Continuous
        || settings.unfocused_mode != bevy_winit::UpdateMode::Continuous
    {
        *settings = bevy_winit::WinitSettings::continuous();
    }
}

// Match Bevy's stacking, clipping and pointer-transparent containers. Text and
// images remain inspectable even when they pass input to the enclosing button.
fn node_at(world: &World, point: Vec2) -> Option<Entity> {
    use bevy::ui::{CalculatedClip, UiStack};

    world
        .get_resource::<UiStack>()?
        .uinodes
        .iter()
        .rev()
        .copied()
        .find(|&entity| {
            if world.get::<Pickable>(entity).is_some_and(|pick| !pick.is_hoverable)
                && world.get::<Text>(entity).is_none()
                && world.get::<ImageNode>(entity).is_none()
                && world.get::<bevy_resvg::prelude::UiSvg>(entity).is_none()
            {
                return false;
            }
            let (Some(node), Some(transform)) = (
                world.get::<ComputedNode>(entity),
                world.get::<UiGlobalTransform>(entity),
            ) else {
                return false;
            };
            world
                .get::<InheritedVisibility>(entity)
                .is_some_and(|visibility| visibility.get())
                && node.size().min_element() > 0.0
                && node.contains_point(*transform, point)
                && world
                    .get::<CalculatedClip>(entity)
                    .is_none_or(|clip| clip.contains_point(point))
        })
}

fn snapshot(In(params): In<Option<Value>>, world: &mut World) -> BrpResult {
    let picked = params
        .and_then(|value| serde_json::from_value::<Vec2>(value.get("point")?.clone()).ok())
        .and_then(|point| node_at(world, point))
        .map(Entity::to_bits);
    let frame = world.resource::<FrameCount>().0;
    let windows: Vec<_> = world
        .query_filtered::<(Entity, &Window), With<PrimaryWindow>>()
        .iter(world)
        .map(|(entity, window)| {
            json!({
                "entity": entity.to_bits(), "width": window.width(),
                "height": window.height(), "scale_factor": window.scale_factor()
            })
        })
        .collect();
    let nodes: Vec<_> = world
        .query::<(
            Entity,
            &ComputedNode,
            &UiGlobalTransform,
            Option<&Name>,
            Option<&Text>,
            Option<&TextFont>,
            Option<&ChildOf>,
            Option<&ScrollPosition>,
            Option<&bevy::a11y::AccessibilityNode>,
            Option<&bevy::ui::InteractionDisabled>,
            Has<bevy::ui::Checked>,
            &InheritedVisibility,
        )>()
        .iter(world)
        .map(
            |(
                entity,
                node,
                transform,
                name,
                text,
                font,
                parent,
                scroll,
                accessibility,
                disabled,
                checked,
                visibility,
            )| {
                let font_size_px = font.and_then(|font| match font.font_size {
                    bevy::text::FontSize::Px(size) => Some(size),
                    _ => None,
                });
                json!({
                    "entity": entity.to_bits(), "name": name.map(Name::as_str),
                    "text": text.map(|text| text.0.as_str()),
                    "label": accessibility.and_then(|accessibility| accessibility.label()),
                    "disabled": disabled.is_some(),
                    "checked": checked,
                    "inherited_visible": visibility.get(),
                    "font_size_px": font_size_px,
                    "font_weight": font.map(|font| font.weight.0),
                    "parent": parent.map(|parent| parent.parent().to_bits()),
                    "center_physical": [transform.translation.x, transform.translation.y],
                    "size_physical": [node.size().x, node.size().y],
                    "scroll": scroll.map(|scroll| [scroll.x, scroll.y])
                })
            },
        )
        .collect();
    let page = crate::debug_page_snapshot(world);
    let focus = world
        .get_resource::<bevy::input_focus::InputFocus>()
        .and_then(bevy::input_focus::InputFocus::get)
        .map(Entity::to_bits);
    let focus_visible = world
        .get_resource::<bevy::input_focus::InputFocusVisible>()
        .is_some_and(|visible| visible.0);
    let overlay = world
        .get_resource::<ui_widget::design_system::OpenOverlays>()
        .and_then(ui_widget::design_system::OpenOverlays::top)
        .map(Entity::to_bits);
    Ok(
        json!({"frame": frame, "windows": windows, "page": page, "nodes": nodes, "picked": picked,
        "focused_entity": focus, "focus_visible": focus_visible, "top_overlay": overlay}),
    )
}

#[derive(Resource, Default)]
struct Capture {
    ticket: u64,
    result: Option<Result<Vec<u8>, String>>,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[derive(Resource)]
pub(crate) struct OffscreenTarget(pub Handle<Image>);

fn capture(
    _: In<Option<Value>>,
    mut commands: Commands,
    mut state: ResMut<Capture>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))] offscreen: Option<Res<OffscreenTarget>>,
) -> BrpResult {
    state.ticket += 1;
    state.result = None;
    let ticket = state.ticket;
    let screenshot = Screenshot::primary_window();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let screenshot = offscreen.map_or(screenshot, |target| Screenshot::image(target.0.clone()));
    commands
        .spawn(screenshot)
        .observe(move |event: On<ScreenshotCaptured>, mut state: ResMut<Capture>| {
            if state.ticket != ticket {
                return;
            }
            state.result = Some((|| {
                let image = event.image.clone().try_into_dynamic().map_err(|e| e.to_string())?;
                let mut bytes = Cursor::new(Vec::new());
                image::DynamicImage::ImageRgb8(image.to_rgb8())
                    .write_to(&mut bytes, image::ImageFormat::Png)
                    .map_err(|e| e.to_string())?;
                Ok(bytes.into_inner())
            })());
        });
    Ok(json!({"ticket": ticket}))
}

fn capture_status(params: In<Option<Value>>, state: Res<Capture>) -> BrpResult {
    let ticket = params
        .0
        .as_ref()
        .and_then(|value| value.get("ticket"))
        .and_then(Value::as_u64);
    if ticket != Some(state.ticket) || state.ticket == 0 {
        return Err(BrpError {
            code: -32602,
            message: "Unknown or superseded capture ticket".into(),
            data: None,
        });
    }
    match &state.result {
        None => Ok(json!({"status": "pending"})),
        Some(Ok(png)) => Ok(json!({"status": "complete", "png": png})),
        Some(Err(message)) => Err(BrpError {
            code: -32603,
            message: message.clone(),
            data: None,
        }),
    }
}
