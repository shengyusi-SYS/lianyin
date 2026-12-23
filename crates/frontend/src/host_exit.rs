use std::time::{Duration, Instant};

use bevy::prelude::*;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use bevy::window::PrimaryWindow;
use lianyin_share::frontend_wake::FrontendWakeHandle;
use tokio::sync::watch;

use crate::{lifecycle::GuiLifecycleState, ui::view::startup_frame};

const SHOW_AFTER: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Requests,
    Runtime,
    Storage,
}

#[derive(Clone, Copy, Debug)]
pub enum Progress {
    Running,
    Waiting {
        stage: Stage,
        started: Instant,
        entered_stage: Instant,
    },
    Complete,
    ForceRequested,
}

/// Out-of-band shutdown control shared by the native host and the window.
/// This watch and its wake handle do not require the backend Tokio runtime.
#[derive(Clone, Resource)]
pub struct ExitControl {
    progress: watch::Sender<Progress>,
    wake: FrontendWakeHandle,
}

impl ExitControl {
    pub fn new(wake: FrontendWakeHandle) -> Self {
        Self {
            progress: watch::channel(Progress::Running).0,
            wake,
        }
    }

    pub fn request(&self) {
        if self.progress.send_if_modified(|progress| {
            if !matches!(progress, Progress::Running) {
                return false;
            }
            let now = Instant::now();
            *progress = Progress::Waiting {
                stage: Stage::Requests,
                started: now,
                entered_stage: now,
            };
            true
        }) {
            self.wake_ui();
        }
    }

    pub async fn requested(&self) {
        let mut progress = self.progress.subscribe();
        let _ = progress.wait_for(|state| !matches!(state, Progress::Running)).await;
    }

    pub fn advance(&self, stage: Stage) {
        if self.progress.send_if_modified(|progress| {
            let Progress::Waiting {
                stage: current,
                entered_stage,
                ..
            } = progress
            else {
                return false;
            };
            if *current == stage {
                return false;
            }
            *current = stage;
            *entered_stage = Instant::now();
            true
        }) {
            self.wake_ui();
        }
    }

    pub fn complete(&self) {
        if self.progress.send_if_modified(|progress| {
            if matches!(progress, Progress::ForceRequested | Progress::Complete) {
                return false;
            }
            *progress = Progress::Complete;
            true
        }) {
            self.wake_ui();
        }
    }

    pub(crate) fn force(&self) {
        if self.progress.send_if_modified(|progress| {
            if !matches!(progress, Progress::Waiting { .. }) {
                return false;
            }
            *progress = Progress::ForceRequested;
            true
        }) {
            self.wake_ui();
        }
    }

    pub fn progress(&self) -> Progress {
        *self.progress.borrow()
    }

    pub(crate) fn show_feedback(&self) -> bool {
        matches!(self.progress(), Progress::Waiting { started, .. } if started.elapsed() >= SHOW_AFTER)
    }

    fn wake_ui(&self) {
        if let Err(error) = self.wake.wake() {
            tracing::debug!(%error, "Could not wake the closing frontend");
        }
    }
}

pub(crate) fn install_projection(app: &mut App) {
    app.init_resource::<HostExitUi>()
        .add_systems(
            PreUpdate,
            drive_host_exit
                .after(bevy::input::InputSystems)
                .before(bevy::input_focus::InputFocusSystems::Dispatch),
        )
        .add_systems(Last, keep_host_exit_responsive);
}

#[derive(Resource, Default)]
pub(crate) struct HostExitUi {
    pub(crate) active: bool,
    root: Option<Entity>,
    feedback: Option<Entity>,
    stage: Option<Stage>,
    force_button: Option<Entity>,
    force_container: Option<Entity>,
    exit_sent: bool,
}

#[derive(Component)]
struct ExitStageText;

pub(crate) fn begin_host_exit_ui(world: &mut World) {
    let mut ui = world.resource_mut::<HostExitUi>();
    ui.active = true;
    world
        .resource_mut::<NextState<GuiLifecycleState>>()
        .set(GuiLifecycleState::ShuttingDown);
}

pub(crate) fn force_eligible(stage: Stage, started: Instant, entered_stage: Instant) -> bool {
    started.elapsed() >= Duration::from_secs(60)
        || (stage != Stage::Requests && entered_stage.elapsed() >= Duration::from_secs(30))
}

pub(crate) fn drive_host_exit(world: &mut World) {
    let Some(exit) = world.get_resource::<ExitControl>().cloned() else {
        return;
    };
    let progress = exit.progress();
    if matches!(progress, Progress::Running) {
        return;
    }
    let activated = world.resource::<State<GuiLifecycleState>>().get() == &GuiLifecycleState::Activated;
    if !world.resource::<HostExitUi>().active {
        if !activated {
            return;
        }
        begin_host_exit_ui(world);
    }
    if matches!(progress, Progress::Complete | Progress::ForceRequested) {
        if !world.resource::<HostExitUi>().exit_sent {
            world.resource_mut::<HostExitUi>().exit_sent = true;
            world.write_message(AppExit::Success);
        }
        return;
    }
    let Progress::Waiting {
        stage,
        started,
        entered_stage,
    } = progress
    else {
        return;
    };

    // The topmost surface blocks pointer input before feedback is shown.
    if world.resource::<HostExitUi>().root.is_none() {
        let root = world
            .spawn((
                Name::new("host_exit"),
                crate::ui::layout::OrdinarySkinScope,
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    align_items: AlignItems::FlexStart,
                    justify_content: JustifyContent::Center,
                    overflow: Overflow::hidden(),
                    ..default()
                },
                GlobalZIndex(i32::MAX),
                Pickable::default(),
            ))
            .id();
        world.resource_mut::<HostExitUi>().root = Some(root);
        if let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
            focus.set(root, bevy::input_focus::FocusCause::Navigated);
        }
    }

    // Clear keyboard shortcuts and text input before focused-input dispatch.
    // This surface has at most one action; Enter/Space invoke it directly once
    // it is eligible, independently of the backend runtime and business queue.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let activate_force = world
        .get_resource::<ButtonInput<KeyCode>>()
        .is_some_and(|keys| keys.just_pressed(KeyCode::Enter) || keys.just_pressed(KeyCode::Space))
        && world.resource::<HostExitUi>().force_button.is_some();
    if let Some(mut keys) = world.get_resource_mut::<ButtonInput<KeyCode>>() {
        keys.reset_all();
    }
    if let Some(mut keys) = world.get_resource_mut::<Messages<bevy::input::keyboard::KeyboardInput>>() {
        keys.clear();
    }
    if let Some(mut mouse) = world.get_resource_mut::<ButtonInput<MouseButton>>() {
        mouse.reset(MouseButton::Back);
        mouse.reset(MouseButton::Forward);
    }
    if let Some(mut wheel) = world.get_resource_mut::<Messages<bevy::input::mouse::MouseWheel>>() {
        wheel.clear();
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if activate_force && force_eligible(stage, started, entered_stage) {
        exit.force();
        return;
    }
    if !exit.show_feedback() {
        return;
    }
    let root = world
        .resource::<HostExitUi>()
        .root
        .expect("exit input shield was created above");
    if world.resource::<HostExitUi>().feedback.is_none() {
        let i18n = world.resource::<crate::i18n::I18n>();
        let icons = world.get_resource::<crate::plugin::svg_icon::ResSvgIcons>();
        let brand = startup_frame::brand(
            i18n.t("startup-app-name"),
            icons.map(|icons| icons.icons.lianyin_icon()),
        );
        let heading = startup_frame::heading(i18n.t("app-exit-title"));
        let status = startup_frame::status(
            icons.map(|icons| icons.icons.loader_circle()),
            (ExitStageText, Text::default()),
        );
        world
            .entity_mut(root)
            .insert(ui_widget::ThemeBackgroundColor(ui_widget::tokens::WINDOW_BG));
        let panel = world
            .spawn((
                ChildOf(root),
                startup_frame::column(),
                children![brand, heading, status],
            ))
            .id();
        world.resource_mut::<HostExitUi>().feedback = Some(panel);
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            // A slow quit from the tray uses the existing native show/restore action.
            let mut windows = world.query_filtered::<(Entity, &mut Window), With<PrimaryWindow>>();
            if let Ok((entity, mut window)) = windows.single_mut(world) {
                window.visible = true;
                window.set_minimized(false);
                world.insert_resource(crate::plugin::tray::NativeWindowActivationRequest(entity));
            }
            if let Some(mut power) = world.get_resource_mut::<crate::plugin::window_power::DesktopWindowPowerState>() {
                *power = crate::plugin::window_power::DesktopWindowPowerState::VisibleInteractive;
            }
            if let Some(mut timing) = world.get_resource_mut::<crate::plugin::window_power::DesktopWindowPowerTiming>()
            {
                timing.hidden_entered_at = None;
            }
        }
    }
    if world.resource::<HostExitUi>().stage != Some(stage) {
        let key = match stage {
            Stage::Requests => "app-exit-requests",
            Stage::Runtime => "app-exit-runtime",
            Stage::Storage => "app-exit-storage",
        };
        let text = world.resource::<crate::i18n::I18n>().t(key);
        let mut texts = world.query_filtered::<&mut Text, With<ExitStageText>>();
        for mut target in texts.iter_mut(world) {
            if target.0 != text {
                target.0.clone_from(&text);
            }
        }
        world.resource_mut::<HostExitUi>().stage = Some(stage);
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if !force_eligible(stage, started, entered_stage) {
        let container = world.resource_mut::<HostExitUi>().force_container.take();
        if let Some(container) = container {
            world.entity_mut(container).despawn();
            world.resource_mut::<HostExitUi>().force_button = None;
            if let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
                focus.set(root, bevy::input_focus::FocusCause::Navigated);
            }
        }
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if force_eligible(stage, started, entered_stage) && world.resource::<HostExitUi>().force_button.is_none() {
        let panel = world
            .resource::<HostExitUi>()
            .feedback
            .expect("feedback was created above");
        let label = world.resource::<crate::i18n::I18n>().t("app-exit-force");
        let hint = world.resource::<crate::i18n::I18n>().t("app-exit-force-hint");
        let force_container = world
            .spawn((
                ChildOf(panel),
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: px(16),
                    margin: UiRect::top(px(16)),
                    align_items: AlignItems::FlexEnd,
                    ..default()
                },
            ))
            .id();
        world.spawn((
            ChildOf(force_container),
            Text::new(hint),
            ui_widget::ThemedText,
            TextFont {
                font_size: bevy::text::FontSize::Px(14.0),
                ..default()
            },
            ui_widget::ThemeTextColor(ui_widget::tokens::COLOR_DANGER),
        ));
        let button = world
            .spawn((
                ChildOf(force_container),
                ui_widget::design_system::labelled_button(
                    (label).into(),
                    ui_widget::design_system::ButtonKind::Destructive,
                    None,
                ),
            ))
            .observe(force_host_exit)
            .id();
        world.resource_mut::<HostExitUi>().force_button = Some(button);
        world.resource_mut::<HostExitUi>().force_container = Some(force_container);
        if let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
            focus.set(button, bevy::input_focus::FocusCause::Navigated);
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn force_host_exit(_event: On<ui_widget::TapActivate>, exit: Res<ExitControl>) {
    if let Progress::Waiting {
        stage,
        started,
        entered_stage,
    } = exit.progress()
    {
        if force_eligible(stage, started, entered_stage) {
            exit.force();
        }
    }
}

fn keep_host_exit_responsive(
    ui: Res<HostExitUi>,
    exit: Option<Res<ExitControl>>,
    settings: Option<ResMut<bevy::winit::WinitSettings>>,
) {
    if ui.active && exit.is_some_and(|exit| matches!(exit.progress(), Progress::Waiting { .. })) {
        // Independent of Tokio timers, even when the existing window is hidden.
        if let Some(mut settings) = settings {
            let mode = bevy::winit::UpdateMode::reactive(Duration::from_millis(100));
            if settings.focused_mode != mode || settings.unfocused_mode != mode {
                settings.focused_mode = mode;
                settings.unfocused_mode = mode;
            }
        }
    }
}
