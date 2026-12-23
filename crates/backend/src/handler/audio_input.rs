use anyhow::{Context, Result, ensure};
use lianyin_share::structs::audio_input::{
    AudioInputPurpose, AudioSource, AudioSourceLocation, FilePlaybackBehavior, LOCAL_CAPTURE_SOURCE_ID,
};
use lianyin_share::structs::emit::EmitSenderTrait;
use lianyin_share::structs::invoke::*;
use uuid::Uuid;

use super::{Handler, PreciseGrantEntryPoint};
use crate::music_player::{
    audio_input::capture::CaptureAction,
    types::{PreciseOperationGrant, SavedInputLabel, ZoneInputSource},
};

mod capture;
#[cfg(not(feature = "local-preview"))]
mod overlay;
pub(super) use capture::CaptureRoute;

impl Handler {
    pub async fn list_audio_sources(&self) -> Result<ListAudioSourcesReturn> {
        let mut sources = self.db.list_audio_sources()?;
        sources.retain(|source| source.location.kind().is_available());
        Ok(sources)
    }

    pub async fn save_audio_source(&self, params: SaveAudioSourceInvoke) -> Result<SaveAudioSourceReturn> {
        let name = lianyin_share::user_text::normalize_required_name(&params.name)?;
        validate_location(&params.location)?;
        let capture = matches!(params.location, AudioSourceLocation::LocalCapture { .. });
        let id = if capture {
            LOCAL_CAPTURE_SOURCE_ID
        } else {
            let id = params.id.unwrap_or_else(Uuid::now_v7);
            ensure!(
                id != LOCAL_CAPTURE_SOURCE_ID,
                "The system audio source has its own settings."
            );
            id
        };
        let source = AudioSource {
            id,
            name,
            location: params.location,
            default_zone_id: params.default_zone_id,
            published: false,
        };
        let saved;
        if capture {
            let mut route = self.local_capture_route.lock().await;
            saved = self.db.save_audio_source(source)?;
            let sequence = self.music_player_controller.request_sequence();
            let result = self.apply_capture(&saved, &mut route, sequence).await;
            drop(route);
            self.emit_sender.audio_sources_changed(()).await;
            result?;
        } else {
            saved = self.db.save_audio_source(source)?;
            self.emit_sender.audio_sources_changed(()).await;
        }
        Ok(saved)
    }

    pub async fn set_audio_source_published(&self, params: SetAudioSourcePublishedInvoke) -> Result<()> {
        require_available_source(params.id)?;
        self.db.set_audio_source_published(params.id, params.published)?;
        self.emit_sender.audio_sources_changed(()).await;
        Ok(())
    }

    pub async fn list_peer_audio_sources(
        &self,
        params: ListPeerAudioSourcesInvoke,
    ) -> Result<ListPeerAudioSourcesReturn> {
        let mut sources = self
            .endpoint_or_err()?
            .request_api()
            .list_audio_sources(&params.endpoint_id)
            .await?;
        sources.retain(|source| source.kind.is_available());
        Ok(sources)
    }

    pub async fn delete_audio_source(&self, params: DeleteAudioSourceInvoke) -> Result<DeleteAudioSourceReturn> {
        require_available_source(params.id)?;
        if params.id == LOCAL_CAPTURE_SOURCE_ID {
            let mut route = self.local_capture_route.lock().await;
            self.db.delete_audio_source(params.id)?;
            self.release_capture_binding(&mut route).await;
            self.music_player_controller
                .local_capture(CaptureAction::Disable)
                .await?;
        } else {
            self.db.delete_audio_source(params.id)?;
        }
        self.emit_sender.audio_sources_changed(()).await;
        Ok(())
    }

    pub async fn play_audio_source(&self, params: PlayAudioSourceInvoke) -> Result<PlayAudioSourceReturn> {
        let (location, default_zone, saved) = match params.source {
            #[cfg(feature = "local-preview")]
            AudioSourceSelection::Saved {
                endpoint_id: Some(_), ..
            } => return Err(Self::sharing_disabled()),
            #[cfg(not(feature = "local-preview"))]
            AudioSourceSelection::Saved {
                endpoint_id: Some(endpoint_id),
                id,
            } => {
                require_available_source(id)?;
                let zone = params.zone_id.context("Choose a playback zone.")?;
                let grant = self.audio_input_grant(&zone).await?;
                let client = self
                    .endpoint_or_err()?
                    .request_api()
                    .remote_stream_client(&endpoint_id.to_string())
                    .await?;
                let source = crate::music_player::audio_input::shared::RemoteSource::open(&client, id, 0).await?;
                let purpose = if source.description.kind == lianyin_share::structs::audio_input::AudioSourceKind::File {
                    match params.behavior {
                        Some(behavior) => behavior,
                        None => self.db.get_backend_settings()?.file_playback_behavior,
                    }
                    .purpose()
                } else {
                    AudioInputPurpose::Background
                };
                let label = SavedInputLabel {
                    id,
                    name: source.description.name.clone(),
                    endpoint_id: Some(endpoint_id),
                };
                let clock = self.device_access_coordinator.audio_source_clock(endpoint_id).await;
                let input = self
                    .music_player_controller
                    .subscribe_remote_source(source, clock, client)
                    .await?;
                return self
                    .music_player_controller
                    .submit_audio_location(zone, input, purpose, Some(label), grant)
                    .await;
            }
            AudioSourceSelection::Saved { id, endpoint_id: None } => {
                let source = self
                    .db
                    .list_audio_sources()?
                    .into_iter()
                    .find(|source| source.id == id)
                    .context("Audio source not found.")?;
                (
                    source.location,
                    source.default_zone_id,
                    Some(SavedInputLabel {
                        id: source.id,
                        name: source.name,
                        endpoint_id: None,
                    }),
                )
            }
            AudioSourceSelection::Location { location } => (location, None, None),
        };
        let zone = params.zone_id.or(default_zone).context("Choose a playback zone.")?;
        self.submit_audio_location(zone, location, params.behavior, saved).await
    }

    pub async fn set_file_playback_behavior(
        &self,
        request: SetFilePlaybackBehaviorInvoke,
    ) -> Result<SetFilePlaybackBehaviorReturn> {
        Ok(self
            .db
            .update_backend_settings(|settings| {
                settings.file_playback_behavior = request.behavior;
                Ok(())
            })?
            .file_playback_behavior)
    }

    async fn audio_input_grant(&self, zone_id: &str) -> Result<PreciseOperationGrant> {
        let revision = self.prepare_zone_direct_control(zone_id).await?;
        self.issue_precise_operation_grant(
            &zone_id.to_owned(),
            revision,
            PreciseGrantEntryPoint::ZoneLifecycleModeReplacement,
        )
    }

    pub async fn play_audio_file(&self, params: PlayAudioFileInvoke) -> Result<PlayAudioFileReturn> {
        #[cfg(not(feature = "local-preview"))]
        if let Some(host_endpoint_id) = params.host.filter(|id| id.to_string() != self.local_endpoint_id()) {
            let target = lianyin_share::structs::zone_control::ZoneTarget {
                zone_id: params.zone_id,
                host_endpoint_id,
            };
            return self.send_overlay_file(target, params.path, params.behavior).await;
        }
        ensure!(
            params.host.is_none_or(|id| id.to_string() == self.local_endpoint_id()),
            "Choose a hosted region"
        );

        let mut request = self
            .submit_audio_location(
                params.zone_id,
                AudioSourceLocation::File { path: params.path },
                params.behavior,
                None,
            )
            .await?;
        self.bind_host(&mut request, params.host);
        Ok(request)
    }

    fn bind_host(&self, request: &mut PlayAudioFileReturn, host: Option<lianyin_share::EndpointId>) {
        request.target = host.map(|host_endpoint_id| lianyin_share::structs::zone_control::ZoneTarget {
            host_endpoint_id,
            zone_id: request.zone_id.clone(),
        });
    }

    async fn submit_audio_location(
        &self,
        zone_id: String,
        location: AudioSourceLocation,
        behavior: Option<FilePlaybackBehavior>,
        saved_source: Option<SavedInputLabel>,
    ) -> Result<PlayAudioFileReturn> {
        validate_location(&location)?;
        let purpose = match (&location, behavior) {
            (AudioSourceLocation::File { .. }, None) => {
                self.db.get_backend_settings()?.file_playback_behavior.purpose()
            }
            (AudioSourceLocation::File { .. }, Some(behavior)) => behavior.purpose(),
            _ => AudioInputPurpose::Background,
        };
        let grant = self.audio_input_grant(&zone_id).await?;
        let input = match location {
            AudioSourceLocation::File { path } => ZoneInputSource::File { path },
            AudioSourceLocation::Url { url } => match &saved_source {
                Some(label) => {
                    ZoneInputSource::Live(self.music_player_controller.open_saved_network(label.id, url).await?)
                }
                None => ZoneInputSource::Url { url },
            },
            AudioSourceLocation::LocalCapture { .. } => ZoneInputSource::Live(
                self.music_player_controller
                    .local_capture(CaptureAction::Read)
                    .await?
                    .context("Turn on system audio capture.")?,
            ),
        };
        self.music_player_controller
            .submit_audio_location(zone_id, input, purpose, saved_source, grant)
            .await
    }

    pub async fn local_audio_receiver(&self, params: LocalAudioReceiverInvoke) -> Result<LocalAudioReceiverReturn> {
        crate::local_audio_http::Receivers::manage(self, params.target, params.action).await
    }

    pub(crate) async fn submit_local_audio(
        &self,
        zone_id: String,
        input: crate::music_player::audio_input::live::LiveInput,
        purpose: AudioInputPurpose,
    ) -> Result<PlayAudioFileReturn> {
        let grant = self.audio_input_grant(&zone_id).await?;
        self.music_player_controller
            .submit_audio_location(
                zone_id,
                ZoneInputSource::Live(std::sync::Arc::new(input)),
                purpose,
                None,
                grant,
            )
            .await
    }

    pub async fn get_zone_audio_inputs(&self, params: GetZoneAudioInputsInvoke) -> Result<GetZoneAudioInputsReturn> {
        self.music_player_controller.get_zone_audio_inputs(params.zone_id).await
    }

    pub async fn get_audio_input(&self, params: GetAudioInputInvoke) -> Result<GetAudioInputReturn> {
        #[cfg(not(feature = "local-preview"))]
        if let Some(host_endpoint_id) = params.host.filter(|id| id.to_string() != self.local_endpoint_id()) {
            let target = lianyin_share::structs::zone_control::ZoneTarget {
                zone_id: params.zone_id,
                host_endpoint_id,
            };
            return self.read_member_overlay(target, params.id, false).await;
        }
        ensure!(
            params.host.is_none_or(|id| id.to_string() == self.local_endpoint_id()),
            "Choose a hosted region"
        );

        self.music_player_controller
            .get_audio_input(params.zone_id, params.id)
            .await
            .map(|mut result| {
                if let Some(request) = &mut result {
                    self.bind_host(request, params.host);
                }
                result
            })
    }

    pub async fn stop_audio_input(&self, params: StopAudioInputInvoke) -> Result<StopAudioInputReturn> {
        #[cfg(not(feature = "local-preview"))]
        if let Some(host_endpoint_id) = params.host.filter(|id| id.to_string() != self.local_endpoint_id()) {
            let target = lianyin_share::structs::zone_control::ZoneTarget {
                zone_id: params.zone_id,
                host_endpoint_id,
            };
            return self.read_member_overlay(target, params.id, true).await;
        }
        ensure!(
            params.host.is_none_or(|id| id.to_string() == self.local_endpoint_id()),
            "Choose a hosted region"
        );

        self.ensure_zone_exists_and_controllable(&params.zone_id).await?;
        self.music_player_controller
            .stop_audio_input(params.zone_id, params.id)
            .await
            .map(|mut result| {
                if let Some(request) = &mut result {
                    self.bind_host(request, params.host);
                }
                result
            })
    }

    pub async fn set_zone_mixing(&self, params: SetZoneMixingInvoke) -> Result<SetZoneMixingReturn> {
        ensure!(
            params.settings.background_percent <= 100,
            "Background volume must be between 0 and 100."
        );
        let grant = self.audio_input_grant(&params.zone_id).await?;
        self.music_player_controller
            .set_zone_mixing(params.zone_id, params.settings, grant)
            .await
    }
}

fn require_available_source(id: Uuid) -> Result<()> {
    use lianyin_share::structs::audio_input::AudioSourceKind;
    ensure!(
        id != LOCAL_CAPTURE_SOURCE_ID || AudioSourceKind::SystemAudio.is_available(),
        "Audio source not found."
    );
    Ok(())
}

fn validate_location(location: &AudioSourceLocation) -> Result<()> {
    ensure!(location.kind().is_available(), "Audio source is unavailable.");
    match location {
        AudioSourceLocation::LocalCapture { .. } => {}
        AudioSourceLocation::File { path } => ensure!(
            std::path::Path::new(path).is_absolute(),
            "Choose an absolute audio file path."
        ),
        AudioSourceLocation::Url { url } => {
            crate::music_player::audio_input::queue::network_address(url)?;
            ensure!(
                cfg!(any(
                    target_os = "linux",
                    target_os = "windows",
                    target_os = "macos",
                    target_os = "android",
                    target_os = "ios"
                )),
                "Network audio sources are unavailable on this device."
            );
        }
    }
    Ok(())
}
