//! Paths owned by this app survive an iOS data-container relocation.
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};

pub(crate) struct ManagedContainerPaths {
    home: PathBuf,
    parents: Vec<PathBuf>,
    managed: [PathBuf; 3],
}

impl ManagedContainerPaths {
    pub(crate) fn new(home: &Path, profile: &Path) -> Result<Self> {
        ensure!(home.is_absolute(), "application container must be absolute");
        ensure!(
            home.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| uuid::Uuid::parse_str(name).is_ok()),
            "application container identity is missing"
        );
        let profile = profile
            .strip_prefix(home)
            .context("profile is outside the application container")?;
        ensure!(
            !profile.as_os_str().is_empty() && !profile.components().any(|c| c == Component::ParentDir),
            "profile must be inside the application container"
        );
        let parent = home
            .parent()
            .context("application container parent is missing")?
            .to_owned();
        let mut parents = vec![parent.clone()];
        // Foundation and filesystem APIs may spell the same iOS root with or
        // without /private. Do not canonicalize an old, no-longer-existing root.
        if parent == Path::new("/private/var/mobile/Containers/Data/Application") {
            parents.push(PathBuf::from("/var/mobile/Containers/Data/Application"));
        } else if parent == Path::new("/var/mobile/Containers/Data/Application") {
            parents.push(PathBuf::from("/private/var/mobile/Containers/Data/Application"));
        }
        Ok(Self {
            home: home.to_owned(),
            parents,
            managed: [
                PathBuf::from("Documents/Music"),
                profile.join("library"),
                profile.join("audio-cache"),
            ],
        })
    }

    #[cfg(target_os = "ios")]
    pub(crate) fn for_profile(profile: &Path) -> Result<Self> {
        let music = lianyin_share::ios_media_dir()?;
        let home = music
            .parent()
            .and_then(Path::parent)
            .context("application music root is missing")?;
        Self::new(home, profile)
    }

    /// Binary SQL prefix ranges prefilter possible old container paths. Exact
    /// UUID and managed-directory membership are checked by `relocated`.
    pub(crate) fn candidate_ranges(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.parents
            .iter()
            .map(|parent| (format!("{}/", parent.display()), format!("{}0", parent.display())))
    }

    pub(crate) fn current_range(&self) -> (String, String) {
        (format!("{}/", self.home.display()), format!("{}0", self.home.display()))
    }

    pub(crate) fn relocated(&self, path: &Path) -> Option<PathBuf> {
        if path.components().any(|component| component == Component::ParentDir) {
            return None;
        }
        let relative = self.parents.iter().find_map(|parent| path.strip_prefix(parent).ok())?;
        let mut components = relative.components();
        let Component::Normal(container) = components.next()? else {
            return None;
        };
        uuid::Uuid::parse_str(container.to_str()?).ok()?;
        let suffix = components.as_path();
        if !self.managed.iter().any(|root| suffix.starts_with(root)) {
            return None;
        }
        let relocated = self.home.join(suffix);
        (relocated != path).then_some(relocated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ios_file_container_paths_match_managed_components_and_private_alias() {
        let old = "/var/mobile/Containers/Data/Application/00000000-0000-4000-8000-000000000001";
        let home = Path::new("/private/var/mobile/Containers/Data/Application/00000000-0000-4000-8000-000000000002");
        let paths = ManagedContainerPaths::new(home, &home.join("Library/Application Support/lianyin")).unwrap();
        assert_eq!(
            paths.relocated(&Path::new(old).join("Documents/Music/中文.wav")),
            Some(home.join("Documents/Music/中文.wav"))
        );
        assert_eq!(
            paths.relocated(&Path::new(old).join("Documents/Music-other/keep.wav")),
            None
        );
        assert_eq!(
            paths.relocated(&Path::new(old).join("Documents/Music/../../other.wav")),
            None
        );
        assert_eq!(paths.relocated(&home.join("Documents/Music/中文.wav")), None);
    }
}
