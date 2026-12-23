use std::{fs, io::Write, path::Path};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
pub(super) enum Locale {
    #[serde(rename = "en")]
    #[value(name = "en")]
    #[default]
    English,
    #[serde(rename = "zh-CN")]
    #[value(name = "zh-CN")]
    Chinese,
}

impl Locale {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Chinese => "zh-CN",
        }
    }

    pub(super) fn from_system(value: &str) -> Self {
        if value.to_ascii_lowercase().starts_with("zh") {
            Self::Chinese
        } else {
            Self::English
        }
    }

    pub(super) fn text(self, english: &'static str, chinese: &'static str) -> &'static str {
        match self {
            Self::English => english,
            Self::Chinese => chinese,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Preferences {
    locale: Locale,
}

pub(super) fn load(profile: &Path) -> Result<Option<Locale>> {
    let path = profile.join("config/cli.json");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("read CLI language preference"),
    };
    serde_json::from_slice::<Preferences>(&bytes)
        .map(|settings| Some(settings.locale))
        .context("read CLI language preference")
}

pub(super) fn save(profile: &Path, locale: Locale) -> Result<()> {
    let directory = profile.join("config");
    fs::create_dir_all(&directory).context("prepare CLI preferences directory")?;
    let mut file = tempfile::NamedTempFile::new_in(&directory).context("prepare CLI language preference")?;
    serde_json::to_writer_pretty(&mut file, &Preferences { locale }).context("write CLI language preference")?;
    file.write_all(b"\n").context("write CLI language preference")?;
    file.persist(directory.join("cli.json"))
        .context("save CLI language preference")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_locale_remembers_selection_without_changing_gui_or_another_profile() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("selected");
        let other = root.path().join("other");
        assert_eq!(load(&profile).unwrap(), None);
        fs::create_dir_all(profile.join("config")).unwrap();
        fs::write(profile.join("config/frontend.json"), br#"{"locale":"en"}"#).unwrap();
        save(&profile, Locale::Chinese).unwrap();
        assert_eq!(load(&profile).unwrap(), Some(Locale::Chinese));
        assert_eq!(load(&other).unwrap(), None);
        assert_eq!(
            fs::read(profile.join("config/frontend.json")).unwrap(),
            br#"{"locale":"en"}"#
        );
        save(&profile, Locale::English).unwrap();
        assert_eq!(load(&profile).unwrap(), Some(Locale::English));
        assert_eq!(Locale::from_system("zh_CN.UTF-8"), Locale::Chinese);
        assert_eq!(Locale::from_system("en-US"), Locale::English);
    }
}
