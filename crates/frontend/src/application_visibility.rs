#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ActivityVisibility {
    #[default]
    Unknown,
    #[cfg(any(target_os = "android", target_os = "ios", test))]
    Visible,
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ActivityVisibilityState {
    current_generation: u64,
    visibility: ActivityVisibility,
    has_visible_history: bool,
    recovery_generation: u64,
}

impl ActivityVisibilityState {
    pub(crate) fn visibility(self) -> ActivityVisibility {
        self.visibility
    }

    pub(crate) fn recovery_generation(self) -> u64 {
        self.recovery_generation
    }

    #[cfg(any(target_os = "android", target_os = "ios", test))]
    pub(crate) fn transition(self, generation: u64, visible: bool, active_generation: u64) -> Self {
        if generation != active_generation {
            return self;
        }

        let next_visibility = if visible {
            ActivityVisibility::Visible
        } else {
            ActivityVisibility::Hidden
        };
        if self.current_generation == generation && self.visibility == next_visibility {
            return self;
        }

        let should_recover = visible
            && self.has_visible_history
            && (self.current_generation != generation || self.visibility == ActivityVisibility::Hidden);

        Self {
            current_generation: generation,
            visibility: next_visibility,
            has_visible_history: self.has_visible_history || visible,
            recovery_generation: self.recovery_generation + u64::from(should_recover),
        }
    }
}

fn activity_visibility_sender() -> &'static tokio::sync::watch::Sender<ActivityVisibilityState> {
    static SENDER: std::sync::OnceLock<tokio::sync::watch::Sender<ActivityVisibilityState>> =
        std::sync::OnceLock::new();
    SENDER.get_or_init(|| {
        let (sender, _receiver) = tokio::sync::watch::channel(ActivityVisibilityState::default());
        sender
    })
}

pub(crate) fn subscribe() -> tokio::sync::watch::Receiver<ActivityVisibilityState> {
    activity_visibility_sender().subscribe()
}

#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) fn current_visibility() -> ActivityVisibility {
    activity_visibility_sender().borrow().visibility()
}

#[cfg(target_os = "ios")]
pub(crate) fn set_ios_visible(visible: bool) {
    activity_visibility_sender().send_modify(|state| {
        *state = state.transition(0, visible, 0);
    });
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeOnActivityVisibilityChanged<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    visible: jni::sys::jboolean,
    generation: jni::sys::jlong,
) {
    let active_generation = lianyin_device_name::current_activity_generation();
    activity_visibility_sender().send_modify(|state| {
        *state = state.transition(generation as u64, visible, active_generation);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_activity_visibility_cold_start_first_start_does_not_recover() {
        let state = ActivityVisibilityState::default().transition(1, true, 1);

        assert_eq!(state.current_generation, 1);
        assert_eq!(state.visibility(), ActivityVisibility::Visible);
        assert!(state.has_visible_history);
        assert_eq!(state.recovery_generation(), 0);
    }

    #[test]
    fn android_activity_visibility_same_generation_stop_start_recovers_once_despite_duplicates() {
        let visible = ActivityVisibilityState::default().transition(4, true, 4);
        let hidden = visible.transition(4, false, 4).transition(4, false, 4);
        let recovered = hidden.transition(4, true, 4).transition(4, true, 4);

        assert_eq!(hidden.visibility(), ActivityVisibility::Hidden);
        assert_eq!(recovered.visibility(), ActivityVisibility::Visible);
        assert_eq!(recovered.recovery_generation(), 1);
    }

    #[test]
    fn android_activity_visibility_new_activity_first_start_recovers_after_visible_history() {
        let first = ActivityVisibilityState::default().transition(7, true, 7);
        let recreated = first.transition(8, true, 8);

        assert_eq!(recreated.current_generation, 8);
        assert_eq!(recreated.visibility(), ActivityVisibility::Visible);
        assert_eq!(recreated.recovery_generation(), 1);
    }

    #[test]
    fn android_activity_visibility_stale_generation_stop_cannot_hide_current_activity() {
        let current = ActivityVisibilityState::default()
            .transition(10, true, 10)
            .transition(11, true, 11);
        let after_stale_stop = current.transition(10, false, 11);

        assert_eq!(after_stale_stop, current);
        assert_eq!(after_stale_stop.visibility(), ActivityVisibility::Visible);
    }

    #[test]
    fn android_activity_visibility_duplicate_start_and_stop_are_idempotent() {
        let visible = ActivityVisibilityState::default().transition(3, true, 3);
        assert_eq!(visible.transition(3, true, 3), visible);

        let hidden = visible.transition(3, false, 3);
        assert_eq!(hidden.transition(3, false, 3), hidden);
    }
}
