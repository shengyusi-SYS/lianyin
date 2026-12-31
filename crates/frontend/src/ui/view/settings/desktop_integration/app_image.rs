//! The AppImage mount disappears on exit. Use the package's own desktop
//! template with the persistent executable and icon in the user's XDG tree.
use anyhow::{Context, Result};
use gtk::glib::{KeyFile, KeyFileFlags};
use std::path::Path;

const DESKTOP: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../packaging/linux/lianyin.desktop"
));

fn entry(image: &Path, icon: &Path) -> Result<String> {
    let image = image.to_str().context("AppImage path is not UTF-8")?;
    let key = KeyFile::new();
    key.load_from_data(DESKTOP, KeyFileFlags::KEEP_TRANSLATIONS)?;
    let group = "Desktop Entry";
    // Quote the executable as one Exec argument. GLib handles the separate
    // key-file escaping layer, including backslashes and localized labels.
    let mut quoted = String::from("\"");
    for c in image.chars() {
        match c {
            '"' | '\\' | '$' | '`' => quoted.push('\\'),
            '%' => quoted.push('%'),
            _ => {}
        }
        quoted.push(c);
    }
    quoted.push('"');
    let exec = key.string(group, "Exec")?.replacen("lianyin", &quoted, 1);
    key.set_string(group, "Exec", &exec);
    key.set_string(group, "TryExec", image);
    key.set_string(group, "Icon", icon.to_str().context("Icon path is not UTF-8")?);
    Ok(key.to_data().to_string())
}

pub(super) async fn register_player(image: &Path) -> Result<()> {
    let data = gtk::glib::user_data_dir();
    let apps = data.join("applications");
    let path = apps.join("fun.eztools.lianyin.desktop");
    let icons = data.join("icons/hicolor/scalable/apps");
    let icon = icons.join("fun.eztools.lianyin.svg");
    let contents = entry(image, &icon)?;
    if tokio::fs::read_to_string(&path).await.ok().as_ref() == Some(&contents) && tokio::fs::try_exists(&icon).await? {
        return Ok(());
    }
    tokio::fs::create_dir_all(&apps).await?;
    tokio::fs::create_dir_all(icons).await?;
    let bundled_icon = std::env::current_exe()?
        .with_file_name("assets")
        .join("icons/lianyin-icon.svg");
    tokio::fs::copy(bundled_icon, icon).await?;
    tokio::fs::write(path, contents).await?;
    // Some desktops maintain their own cache without desktop-file-utils.
    let _ = tokio::process::Command::new("update-desktop-database")
        .arg(apps)
        .status()
        .await;
    Ok(())
}
