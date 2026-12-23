use lianyin_share::structs::{music::MusicId, request::RemoteMusicSnapshot, sharing::TrackResolutionSummary};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteSnapshotTrackIds {
    pub remote_music_ids: Vec<MusicId>,
    pub invalid_count: usize,
}

pub(crate) fn parse_remote_snapshot_track_ids(tracks: &[RemoteMusicSnapshot]) -> RemoteSnapshotTrackIds {
    let mut remote_music_ids = Vec::with_capacity(tracks.len());
    let mut invalid_count = 0;

    for track in tracks {
        match track.remote_music_id.clone().try_into() {
            Ok(music_id) => remote_music_ids.push(music_id),
            Err(_) => invalid_count += 1,
        }
    }

    RemoteSnapshotTrackIds {
        remote_music_ids,
        invalid_count,
    }
}

pub(crate) fn track_resolution_summary(total_count: usize, resolved_count: usize) -> TrackResolutionSummary {
    TrackResolutionSummary {
        total_count,
        resolved_count,
        unavailable_count: total_count.saturating_sub(resolved_count),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_remote_snapshot_track_ids_and_counts_invalid_items() {
        let first = uuid::Uuid::now_v7().to_string();
        let second = uuid::Uuid::now_v7().to_string();
        let parsed = parse_remote_snapshot_track_ids(&[
            RemoteMusicSnapshot {
                origin: None,
                remote_music_id: first.clone(),
            },
            RemoteMusicSnapshot {
                origin: None,
                remote_music_id: "not-a-music-id".to_string(),
            },
            RemoteMusicSnapshot {
                origin: None,
                remote_music_id: second.clone(),
            },
        ]);

        assert_eq!(parsed.invalid_count, 1);
        assert_eq!(
            parsed.remote_music_ids.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
            vec![first.as_str(), second.as_str()]
        );
    }

    #[test]
    fn track_resolution_summary_counts_unavailable_tracks() {
        assert_eq!(
            track_resolution_summary(4, 2),
            TrackResolutionSummary {
                total_count: 4,
                resolved_count: 2,
                unavailable_count: 2,
            }
        );
    }
}
