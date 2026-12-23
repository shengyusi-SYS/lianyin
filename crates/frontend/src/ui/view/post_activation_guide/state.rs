use bevy::prelude::Resource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GuideStep {
    Library,
    Devices,
}

#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub(crate) struct PostActivationGuideState {
    current: GuideStep,
}

impl PostActivationGuideState {
    pub(crate) fn start_with_music() -> Self {
        Self {
            current: GuideStep::Library,
        }
    }

    pub(crate) fn enter_devices(&mut self) {
        self.current = GuideStep::Devices;
    }

    pub(crate) fn return_to_music(&mut self) {
        self.current = GuideStep::Library;
    }

    pub(crate) fn current(&self) -> GuideStep {
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_activation_guide_music_precedes_optional_interconnection() {
        let mut state = PostActivationGuideState::start_with_music();
        assert_eq!(state.current(), GuideStep::Library);
        state.enter_devices();
        assert_eq!(state.current(), GuideStep::Devices);
        state.return_to_music();
        assert_eq!(state.current(), GuideStep::Library);
    }
}
