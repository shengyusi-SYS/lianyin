//! Read the queued choice and assemble paths already known to this host.
//! This stage does no network I/O.
use super::super::queue_deletion::QueueCandidateIdentity;
use super::*;

pub(super) struct Batch {
    pub saved: Vec<Candidate>,
    #[cfg(not(feature = "local-preview"))]
    pub peer: peer::PeerSearch,
    pub queue_audio: Option<lianyin_share::structs::audio_input::QueueAudioSource>,
}

pub(super) fn load(
    db: &AppDb,
    music_id: MusicId,
    _music: &Music,
    queue_candidate: Option<&QueueCandidateIdentity>,
) -> Result<Batch, PreciseCommitError> {
    let binding = match queue_candidate {
        Some(candidate) => match &candidate.cursor {
            lianyin_share::structs::query::PlayCursor::ExplicitEntry { entry_id } => db
                .get_queue_entry_sources(&candidate.queue_id, std::slice::from_ref(entry_id))
                .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?
                .remove(entry_id),
            _ => None,
        },
        None => None,
    };
    let queue_audio = binding.as_ref().and_then(|binding| binding.audio_source.clone());
    if queue_audio.is_some() {
        return Ok(Batch {
            saved: Vec::new(),
            queue_audio,
            #[cfg(not(feature = "local-preview"))]
            peer: Default::default(),
        });
    }
    let saved = db
        .resolve_music_resources(&music_id)
        .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?;
    let ordinary = binding.as_ref().is_none_or(|s| s.file.is_none());
    let mut saved = if let Some(binding) = binding.as_ref() {
        let local_endpoint = db
            .get_auth_identity()
            .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?
            .public_key
            .to_string();
        let has_local_reference = binding
            .original_sources
            .iter()
            .any(|reference| reference.source.endpoint_id == local_endpoint && reference.source.remote_id == music_id);
        let mut saved: Vec<SourceInput> = if has_local_reference {
            // Read this exact reference below, including its constraints;
            // do not leave an unconstrained copy of it ahead in the list.
            Vec::new()
        } else {
            saved.into_iter().map(Into::into).collect()
        };
        // An original reference to this host can remain distinct from the
        // submitter's newly localized catalog row when no content key exists.
        for reference in &binding.original_sources {
            if reference.source.endpoint_id != local_endpoint {
                continue;
            }
            let candidates = db
                .resolve_music_resources(&reference.source.remote_id)
                .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?
                .into_iter()
                .map(Into::into)
                .collect();
            let identity_key = if reference.resource.content_key.is_none() && reference.resource.version.is_none() {
                db.music_resource_content_key(&reference.source.remote_id)
                    .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?
            } else {
                None
            };
            let local = local_reference_candidates(candidates, reference, identity_key);
            // An explicit queue entry outlives the original source's binding.
            // A detached local copy must be opened through its current owner.
            if local.is_empty()
                && let Some(key) = reference.resource.content_key.as_ref()
            {
                let copies = db
                    .local_resources_for_content_key(key)
                    .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?;
                let detached = copies
                    .into_iter()
                    .map(|copy| {
                        let owner = copy.music_id.clone();
                        let mut source = SourceInput::from(copy);
                        source.read_music_id = Some(owner);
                        source
                    })
                    .collect();
                saved.extend(local_reference_candidates(detached, reference, None));
            } else {
                saved.extend(local);
            }
        }
        if let Some(ZoneSelectedFile::Content(key)) = &binding.file {
            // An independent copy has its own read target even when
            // the original entry has lost its resource association.
            for copy in db
                .local_resources_for_content_key(key)
                .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?
            {
                let owner = copy.music_id.clone();
                let mut input = SourceInput::from(copy);
                input.read_music_id = (owner != music_id).then_some(owner);
                saved.push(input);
            }
        }
        known_paths(saved, Some(binding), &local_endpoint)
    } else {
        known_paths(saved.into_iter().map(Into::into).collect(), None, "")
    };
    let entry = queue_candidate.and_then(|q| match &q.cursor {
        lianyin_share::structs::query::PlayCursor::ExplicitEntry { entry_id } => Some(entry_id),
        _ => None,
    });
    let position = if ordinary {
        db.playback_position(&music_id, entry)
            .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?
    } else {
        None
    };
    if let Some(position) = &position {
        let Some(selected) = position.originals.first() else {
            return Err(Zone::source_resolution_unavailable());
        };
        let quality = Quality::of(selected);
        for path in &mut saved {
            path.quality = quality.clone();
        }
        for file in position.originals.iter().skip(1) {
            let quality = Quality::of(file);
            let copies = db
                .resolve_music_resources(&file.music_id)
                .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?;
            let inputs = copies
                .into_iter()
                .map(|copy| {
                    let mut input = SourceInput::from(copy);
                    input.read_music_id = Some(file.music_id.clone());
                    input
                })
                .collect();
            saved.extend(known_paths(inputs, None, "").into_iter().map(|mut candidate| {
                candidate.quality = quality.clone();
                candidate.original = false;
                candidate
            }));
        }
    }

    let instances = saved
        .iter()
        .filter(|candidate| candidate.location == Location::HostFile)
        .filter_map(|candidate| candidate.input.resource.instance_id)
        .collect::<Vec<_>>();
    let origins = db
        .playback_file_origins(&instances)
        .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?;
    for path in &mut saved {
        if path.location == Location::HostFile
            && let Some(origin) = path.input.resource.instance_id.and_then(|id| origins.get(&id))
        {
            path.location = Location::of_file(origin);
        }
    }
    Ok(Batch {
        saved,
        #[cfg(not(feature = "local-preview"))]
        peer: peer::PeerSearch::new(db, &music_id, _music, position, binding.as_ref())?,
        queue_audio,
    })
}

fn local_reference_candidates(
    candidates: Vec<SourceInput>,
    reference: &ZoneQueueSourceReference,
    identity_key: Option<FileContentKey>,
) -> Vec<SourceInput> {
    // An exact original instance keeps every selected constraint. A different
    // owned instance qualifies independently only with evidence of equal bytes.
    let copy_key = match (&reference.resource.content_key, reference.resource.version) {
        (Some(key), _) => Some(key.clone()),
        (None, Some(_)) => None,
        (None, None) => identity_key.or_else(|| {
            candidates
                .iter()
                .find(|candidate| {
                    candidate.resource.instance_id.is_some()
                        && candidate.resource.instance_id == reference.resource.instance_id
                })
                .and_then(|candidate| candidate.resource.content_key.clone())
        }),
    };
    candidates
        .into_iter()
        .filter_map(|mut candidate| {
            if matches!(candidate.locator, ResourceLocator::PeerMusic { .. }) {
                return None;
            }
            let resource = candidate.resource.intersect(&reference.resource).or_else(|| {
                (candidate.resource.instance_id != reference.resource.instance_id
                    && copy_key.is_some()
                    && candidate.resource.content_key == copy_key)
                    .then(|| candidate.resource.clone())
            })?;
            candidate.resource = resource;
            candidate
                .read_music_id
                .get_or_insert_with(|| reference.source.remote_id.clone());
            Some(candidate)
        })
        .collect()
}

impl SourceInput {
    fn restrict(&mut self, file: &ZoneSelectedFile, host: &str) -> bool {
        let restriction = match file {
            ZoneSelectedFile::Content(key) => ResourceReadConstraint {
                content_key: Some(key.clone()),
                ..Default::default()
            },
            ZoneSelectedFile::Instance {
                source,
                instance_id,
                version,
            } => {
                let right_source = match &self.locator {
                    ResourceLocator::LocalFile { .. } => source.endpoint_id == host,
                    ResourceLocator::External { .. } => false,
                    ResourceLocator::PeerMusic { endpoint_id, music_id } => {
                        source.endpoint_id == *endpoint_id && source.remote_id == *music_id
                    }
                };
                if !right_source || self.resource.instance_id != Some(*instance_id) {
                    return false;
                }
                ResourceReadConstraint {
                    version: Some(lianyin_share::structs::resource::ResourceReadVersion::LocalFile(
                        *version,
                    )),
                    ..Default::default()
                }
            }
        };
        let Some(exact) = self.resource.intersect(&restriction) else {
            return false;
        };
        self.resource = exact;
        true
    }
}

fn known_paths(saved: Vec<SourceInput>, binding: Option<&ZoneQueueEntrySources>, host: &str) -> Vec<Candidate> {
    let mut paths = Vec::with_capacity(saved.len());
    let mut seen = HashSet::new();
    // Prioritize the referenced instance over a byte-identical local copy
    // at the final tie break. Input order is lost when ranking the batch.
    let requested_instances = binding
        .into_iter()
        .flat_map(|b| &b.original_sources)
        .filter(|r| r.source.endpoint_id == host)
        .filter_map(|r| r.resource.instance_id)
        .collect::<HashSet<_>>();
    let mut add = |mut input: SourceInput, location| {
        if let Some(file) = binding.and_then(|b| b.file.as_ref())
            && !input.restrict(file, host)
        {
            return;
        }
        if seen.insert(input.clone()) {
            let original = requested_instances.is_empty()
                || input
                    .resource
                    .instance_id
                    .is_some_and(|id| requested_instances.contains(&id));
            paths.push(Candidate {
                #[cfg(not(feature = "local-preview"))]
                discovered: None,
                input,
                location,
                original,
                quality: Quality::default(),
            });
        }
    };
    for input in saved {
        let location = match input.locator {
            ResourceLocator::LocalFile { .. } => Location::HostFile,
            ResourceLocator::External { .. } => Location::HostExternal,
            // A binding supplies precise paths for the submitter and the
            // original. Keep independent paths already known by this host.
            ResourceLocator::PeerMusic {
                ref endpoint_id,
                ref music_id,
            } if binding.is_some_and(|b| {
                let same = |r: &lianyin_share::structs::sharing::RemoteSource| {
                    r.endpoint_id == *endpoint_id && r.remote_id == *music_id
                };
                same(&b.submitter) || b.original_sources.iter().any(|r| same(&r.source))
            }) =>
            {
                continue;
            }
            ResourceLocator::PeerMusic { .. } => Location::Other,
        };
        add(input, location);
    }
    #[cfg(not(feature = "local-preview"))]
    if let Some(binding) = binding {
        peer::add_bound_paths(binding, host, add);
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::{
        resource::ResourceInstanceId, sharing::RemoteSource, zone_control::ZoneQueueSourceReference,
    };

    // T2: go through actual root inheritance, catalog admission and the
    // preparation cursor. A directory entry itself does not imply locality.
    #[tokio::test]
    async fn zone_selection_mounted_recommendation_uses_the_known_local_release_unless_quality_wins() {
        use lianyin_share::structs::library::Library;
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let admit = |root: &str, network: bool, format: &str| {
            let mut library = Library::empty(root.into());
            library.meta.id = root.into();
            library.private.scan_policy.network_mount = network;
            db.create_library(&library).unwrap();
            let path = dir.path().join(format!("track.{format}"));
            std::fs::write(&path, format.as_bytes()).unwrap();
            let mut music = Music::default();
            music.meta.id = MusicId::new();
            music.meta.title = "Song".into();
            music.meta.artist = "Artist".into();
            music.meta.album_artist = "Artist".into();
            music.meta.album = "Release".into();
            music.meta.track_number = 1;
            music.meta.disc_number = 1;
            music.meta.duration_ms = 123_000;
            music.detail.format = format.into();
            music.detail.codec = format.into();
            music.private.library_id = Some(root.into());
            music.private.local_path = lianyin_share::normalize_path(&path);
            let version =
                lianyin_media::file_identity::resource_file_version(&std::fs::metadata(path).unwrap()).unwrap();
            let observation = db.observe_local_resources(&[(music.clone(), version)]).unwrap()[0];
            let task = db.claim_resource_metadata_for_refresh(observation).unwrap().unwrap();
            let task = db.commit_resource_metadata(&task, &music).unwrap().unwrap();
            db.finish_resource_metadata(&task, true).unwrap();
            music
        };
        let disk = admit("disk", false, "mp3");
        let mount = admit("recommendation", true, "flac");
        let batch = load(&db, mount.meta.id.clone(), &mount, None).unwrap();
        let mut choices = batch.saved;
        let first = take_next(&mut choices.clone(), ZoneSourcePreference::HostLocalFirst).unwrap();
        assert_eq!(first.location, Location::HostFile);
        assert_eq!(first.input.read_music_id.as_ref(), Some(&disk.meta.id));
        let quality = take_next(&mut choices, ZoneSourcePreference::QualityFirst).unwrap();
        assert_eq!(quality.location, Location::HostExternal);
        let selected = crate::music_player::local_resource::resolve_local_source(
            db.clone(),
            mount.meta.id,
            quality.input.resource,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            !selected.can_offer_file_to_peer(),
            "a mount timestamp cannot pin peer ranges"
        );
        let LoadSource::LocalFile {
            path,
            resource: Some(identity),
            ..
        } = selected
        else {
            panic!("missing mounted file")
        };
        assert!(identity.file_version.is_some());
        assert!(identity.transfer_constraint().version.is_none());
        crate::resource_reader::open_selected_file(&db, path.as_ref(), &identity)
            .expect("a local seek reopens the original mount");
        assert_eq!(
            take_next(&mut choices, ZoneSourcePreference::QualityFirst)
                .unwrap()
                .location,
            Location::HostFile
        );
    }

    #[test]
    fn zone_shared_source_original_instance_allows_only_proven_equal_local_copies() {
        let original_id = ResourceInstanceId::new();
        let copy_id = ResourceInstanceId::new();
        let key = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
        let other_key = FileContentKey::from_blake3_hex(&"b".repeat(64)).unwrap();
        let reference = ZoneQueueSourceReference {
            source: RemoteSource {
                endpoint_id: "host".into(),
                remote_id: MusicId::new(),
            },
            resource: ResourceReadConstraint {
                instance_id: Some(original_id),
                content_key: Some(key.clone()),
                ..Default::default()
            },
        };
        let candidate = |instance_id, content_key| SourceInput {
            read_music_id: None,
            locator: ResourceLocator::LocalFile {
                path: if instance_id == original_id {
                    "z-original.wav".into()
                } else {
                    "a-copy.wav".into()
                },
            },
            resource: ResourceReadConstraint {
                instance_id: Some(instance_id),
                content_key,
                ..Default::default()
            },
            external_revision: None,
        };
        let copy = candidate(copy_id, Some(key.clone()));
        let selected = local_reference_candidates(
            vec![
                copy.clone(),
                candidate(original_id, Some(key.clone())),
                candidate(ResourceInstanceId::new(), Some(other_key)),
                candidate(ResourceInstanceId::new(), None),
            ],
            &reference,
            None,
        );
        let binding = ZoneQueueEntrySources {
            submitter: reference.source.clone(),
            direct_candidates: vec![],
            original_sources: vec![reference.clone()],
            file: None,
            audio_source: None,
        };
        let mut paths = known_paths(selected.clone(), Some(&binding), "host");
        assert_eq!(paths.len(), 2);
        for expected in [original_id, copy_id] {
            let path = take_next(&mut paths, ZoneSourcePreference::HostLocalFirst).unwrap();
            assert_eq!(path.input.resource.instance_id, Some(expected));
        }
        assert!(
            selected
                .iter()
                .all(|source| source.read_music_id.as_ref() == Some(&reference.source.remote_id))
        );

        let mut without_key = reference.clone();
        without_key.resource.content_key = None;
        assert!(
            local_reference_candidates(vec![copy.clone()], &without_key, None).is_empty(),
            "another instance without equality evidence must not replace the original"
        );
        assert_eq!(
            local_reference_candidates(vec![copy.clone()], &without_key, Some(key.clone())).len(),
            1,
            "the requested catalog's confirmed content identity also proves the copy"
        );
        assert_eq!(
            local_reference_candidates(
                vec![candidate(original_id, Some(key)), copy.clone()],
                &without_key,
                None
            )
            .len(),
            2,
            "the original instance's confirmed bytes can qualify a complete copy"
        );
        without_key.resource.version = Some(lianyin_share::structs::resource::ResourceReadVersion::LocalFile(
            lianyin_share::structs::resource::ResourceFileVersion {
                size: 100,
                modified_ns: Some(1),
            },
        ));
        assert!(local_reference_candidates(vec![copy], &without_key, None).is_empty());
    }

    #[test]
    fn zone_selection_file_constraints_survive_source_changes() {
        use lianyin_share::structs::{
            resource::{ResourceFileVersion, ResourceReadVersion},
            zone_control::ZoneSelectedFile,
        };
        let key = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
        let instance_id = ResourceInstanceId::new();
        let owner = RemoteSource {
            endpoint_id: "B".into(),
            remote_id: MusicId::new(),
        };
        let version = ResourceFileVersion {
            size: 54,
            modified_ns: Some(2),
        };
        let mut input = SourceInput {
            read_music_id: None,
            external_revision: None,
            locator: ResourceLocator::LocalFile { path: "copy".into() },
            resource: ResourceReadConstraint {
                instance_id: Some(instance_id),
                content_key: Some(key.clone()),
                version: None,
            },
        };
        let selected = ZoneSelectedFile::Instance {
            source: owner.clone(),
            instance_id,
            version,
        };
        assert!(!input.restrict(&selected, "A"));
        assert!(input.clone().restrict(&ZoneSelectedFile::Content(key), "A"));
        assert!(!input.restrict(
            &ZoneSelectedFile::Content(FileContentKey::from_blake3_hex(&"b".repeat(64)).unwrap()),
            "A"
        ));
        input.locator = ResourceLocator::PeerMusic {
            endpoint_id: owner.endpoint_id,
            music_id: owner.remote_id,
        };
        assert!(input.restrict(&selected, "A"));
        assert_eq!(input.resource.version, Some(ResourceReadVersion::LocalFile(version)));
    }

    #[cfg(not(feature = "local-preview"))]
    #[test]
    fn zone_shared_source_priority_keeps_submitter_file_before_host_external_and_exact_original() {
        use lianyin_share::structs::zone_control::{ZoneQueueDirectCandidate, ZoneQueueDirectCandidateKind};
        // T0: one shared entry's ordered candidate input, without DB or readers.
        let music_id = MusicId::new();
        let original_music_id = MusicId::new();
        let host_external = ResourceLocator::External {
            library_id: "host-webdav".into(),
            instance_id: ResourceInstanceId::new(),
        };
        let saved = |locator| ResourceReadCandidate {
            music_id: music_id.clone(),
            locator,
            observation: None,
            external_revision: None,
            content_key: None,
            required_content_key: None,
            library_id: None,
            retention: None,
        };
        let file = ResourceReadConstraint {
            instance_id: Some(ResourceInstanceId::new()),
            ..Default::default()
        };
        let external = ResourceReadConstraint {
            instance_id: Some(ResourceInstanceId::new()),
            ..Default::default()
        };
        let original = ResourceReadConstraint {
            content_key: Some(FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap()),
            ..Default::default()
        };
        let binding = ZoneQueueEntrySources {
            file: None,
            audio_source: None,
            submitter: RemoteSource {
                endpoint_id: "B".into(),
                remote_id: music_id.clone(),
            },
            direct_candidates: vec![
                ZoneQueueDirectCandidate {
                    kind: ZoneQueueDirectCandidateKind::External,
                    resource: external.clone(),
                },
                ZoneQueueDirectCandidate {
                    kind: ZoneQueueDirectCandidateKind::File,
                    resource: file.clone(),
                },
            ],
            original_sources: vec![ZoneQueueSourceReference {
                source: RemoteSource {
                    endpoint_id: "C".into(),
                    remote_id: original_music_id.clone(),
                },
                resource: original.clone(),
            }],
        };
        let mut paths = known_paths(
            vec![
                saved(ResourceLocator::LocalFile {
                    path: "host.wav".into(),
                }),
                saved(ResourceLocator::LocalFile {
                    path: "host.wav".into(),
                }),
                saved(host_external.clone()),
                saved(ResourceLocator::PeerMusic {
                    endpoint_id: "known-copy".into(),
                    music_id: music_id.clone(),
                }),
            ]
            .into_iter()
            .map(Into::into)
            .collect(),
            Some(&binding),
            "A",
        );
        let candidates =
            std::iter::from_fn(|| take_next(&mut paths, Default::default()).map(|p| p.input)).collect::<Vec<_>>();
        let labels: Vec<_> = candidates
            .iter()
            .map(|candidate| match &candidate.locator {
                ResourceLocator::LocalFile { .. } => "A-file",
                ResourceLocator::External { .. } => "A-external",
                ResourceLocator::PeerMusic { endpoint_id, .. } if endpoint_id == "B" => {
                    if candidate.resource == file {
                        "B-file"
                    } else {
                        "B-external"
                    }
                }
                ResourceLocator::PeerMusic { endpoint_id, .. } if endpoint_id == "C" => "C",
                _ => "other-known",
            })
            .collect();
        assert_eq!(
            labels,
            ["A-file", "B-file", "A-external", "B-external", "C", "other-known"]
        );
        assert_eq!(
            candidates[0].locator,
            ResourceLocator::LocalFile {
                path: "host.wav".into()
            }
        );
        assert_eq!(
            candidates[1].locator,
            ResourceLocator::PeerMusic {
                endpoint_id: "B".into(),
                music_id: music_id.clone()
            }
        );
        assert_eq!(candidates[2].locator, host_external);
        assert_eq!(
            candidates[3].locator,
            ResourceLocator::PeerMusic {
                endpoint_id: "B".into(),
                music_id
            }
        );
        assert_eq!(
            candidates[4].locator,
            ResourceLocator::PeerMusic {
                endpoint_id: "C".into(),
                music_id: original_music_id
            }
        );
        assert_eq!(candidates[3].resource, external);
        assert_eq!(candidates[4].resource, original);
    }
}
