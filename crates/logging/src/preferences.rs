//! Process preferences are read before business storage starts.
use crate::{LogLevel, filter};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Preferences {
    pub reset_on_restart: bool,
    pub level: Option<LogLevel>,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            reset_on_restart: true,
            level: None,
        }
    }
}
impl Preferences {
    pub fn load(path: &Path) -> io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("Missing preferences directory"))?;
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(file.as_file_mut(), self).map_err(io::Error::other)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
    pub fn initial(&self, environment: Option<&str>) -> filter::InitialFilter {
        let mut initial = filter::initial(environment);
        if initial.source != crate::LogSource::Environment && !self.reset_on_restart {
            if let Some(level) = self.level {
                initial.filter = tracing_subscriber::EnvFilter::new(filter::rules(level));
                initial.source = crate::LogSource::Saved;
                initial.level = Some(level);
            }
        }
        initial
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn process_logging_preferences_restore_only_when_enabled_and_environment_wins() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logging.json");
        assert!(Preferences::load(&path).unwrap().reset_on_restart);
        Preferences {
            reset_on_restart: false,
            level: Some(LogLevel::Debug),
        }
        .save(&path)
        .unwrap();
        let saved = Preferences::load(&path).unwrap();
        assert_eq!(saved.initial(None).level, Some(LogLevel::Debug));
        assert_eq!(saved.initial(Some("error")).source, crate::LogSource::Environment);
        Preferences {
            reset_on_restart: true,
            ..saved
        }
        .save(&path)
        .unwrap();
        assert_eq!(
            Preferences::load(&path).unwrap().initial(None).level,
            Some(LogLevel::Info)
        );
    }
}
