use crate::db::{AppDb, sqlite_store::MusiclistRevisionRecord};
use anyhow::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MusiclistRevisionStatus {
    Available(MusiclistRevisionRecord),
    NotFound,
    NotShareable,
}

pub(crate) trait MusiclistRevisionStore {
    fn current_revision(&self, musiclist_id: &str) -> Result<MusiclistRevisionStatus>;
    fn refresh_revision(&self, musiclist_id: &str) -> Result<MusiclistRevisionStatus>;
}

impl MusiclistRevisionStore for AppDb {
    fn current_revision(&self, musiclist_id: &str) -> Result<MusiclistRevisionStatus> {
        if let Some(record) = self.get_musiclist_revision(musiclist_id)? {
            return Ok(MusiclistRevisionStatus::Available(record));
        }
        self.refresh_revision(musiclist_id)
    }

    fn refresh_revision(&self, musiclist_id: &str) -> Result<MusiclistRevisionStatus> {
        self.refresh_musiclist_revision(musiclist_id)
    }
}
