//! Version summaries and side-by-side review use the same release and file facts.
//! A location outside the inspected files has no known availability.
use super::*;
use crate::ui::widget::catalog_cover::{CatalogCover, CatalogCoverCrop, CatalogCoverFallback};
use lianyin_share::structs::invoke::LocalFileAvailability;

#[derive(Component)]
pub(super) struct Preview(pub(super) Box<MusicFileDetail>);

pub(super) fn join(parts: &[&str]) -> String {
    parts
        .iter()
        .copied()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(super) fn release(entry: &Entry) -> String {
    let b = &entry.basis;
    join(&[
        &b.title,
        &b.artist,
        &b.album,
        &b.album_artist,
        &b.edition,
        &b.release_date,
    ])
}

pub(super) fn common_release(entries: &[Entry]) -> bool {
    let Some(first) = entries.first() else { return false };
    let label = release(first);
    entries.len() > 1 && !label.is_empty() && entries[1..].iter().all(|other| release(other) == label)
}

fn album(i18n: &I18n, entry: &Entry) -> String {
    let b = &entry.basis;
    let mut text = join(&[&b.album, &b.edition, &b.release_date]);
    for (key, n) in [
        ("catalog-position-disc", b.disc_number),
        ("catalog-position-track", b.track_number),
    ] {
        if n != 0 {
            text = join(&[&text, &format!("{} {n}", i18n.t(key))]);
        }
    }
    text
}

fn audio(entry: &Entry) -> String {
    let b = &entry.basis;
    let mut text = if b.format.is_empty() || entry.quality.eq_ignore_ascii_case(&b.format) {
        entry.quality.clone()
    } else {
        join(&[&b.format, &entry.quality])
    };
    if let Some(dsd) = format_dsd(&b.codec, b.sample_rate, true) {
        return join(&[&text, &dsd]);
    }
    if b.bits_per_sample > 0 {
        text = join(&[&text, &format!("{} bit", b.bits_per_sample)]);
    }
    if b.sample_rate > 0 {
        text = join(&[&text, &format!("{} kHz", b.sample_rate as f64 / 1000.)]);
    }
    text
}

fn count(i18n: &I18n, key: &str, n: usize) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("count", n as u32);
    i18n.t_args(key, &args)
}

pub(super) fn edition_facts(i18n: &I18n, entry: &Entry) -> String {
    let origin = if entry.locations.is_empty() {
        i18n.t("music-detail-metadata-only")
    } else if entry.locations.iter().all(|l| matches!(l, Location::Local { .. })) {
        count(i18n, "catalog-version-files", entry.locations.len())
    } else {
        count(i18n, "music-detail-source-count", entry.locations.len())
    };
    join(&[&audio(entry), &origin])
}

fn copy(world: &mut World, parent: Entity, text: String, class: &'static str) {
    if !text.is_empty() {
        let id = note(world, parent, text);
        world.entity_mut(id).insert(ClassList::new(class));
    }
}

fn origin(world: &mut World, parent: Entity, i18n: &I18n, location: &Location) {
    let label = match location {
        Location::Local { library, cached, .. } => {
            library.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
                i18n.t(if *cached {
                    "music-detail-retention-cache"
                } else {
                    "music-detail-retention-long-term"
                })
            })
        }
        Location::External { library } => library.clone(),
        Location::Remote { endpoint } => {
            let source = SourceLabel::new(endpoint, "");
            let id = note(world, parent, source.text(world));
            world.entity_mut(id).insert(source);
            return;
        }
    };
    note(world, parent, label);
}

pub(super) fn summary(world: &mut World, parent: Entity, i18n: &I18n, entry: &Entry, shared: bool) {
    let body = world
        .spawn((ChildOf(parent), Node::default(), ClassList::new("version-copy")))
        .id();
    if !shared {
        copy(
            world,
            body,
            join(&[&entry.basis.title, &entry.basis.artist]),
            "version-strong",
        );
        copy(world, body, album(i18n, entry), "ordinary-track-notice");
    }
    copy(world, body, edition_facts(i18n, entry), "version-strong");
    for location in entry.locations.iter().take(2) {
        origin(world, body, i18n, location);
    }
}

fn details(world: &World, owner: Entity) -> impl Iterator<Item = &MusicFileDetail> {
    let local = live_detail(world, owner).map(|s| &s.detail);
    let target = world
        .get::<Editing>(owner)
        .and_then(|e| world.get::<Preview>(e.root()))
        .map(|v| v.0.as_ref());
    local.into_iter().chain(target)
}

pub(super) fn cover(world: &World, owner: Entity, entry: &Entry) -> String {
    details(world, owner)
        .find(|d| d.catalog_music_id == entry.music_id || d.display_music().meta.id == entry.music_id)
        .map(|d| d.display_music().meta.cover_hash.clone())
        .unwrap_or_default()
}

pub(super) fn song(world: &mut World, owner: Entity, parent: Entity, entry: &Entry) {
    let hash = cover(world, owner, entry);
    let icon = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.music();
    let row = world
        .spawn((ChildOf(parent), Node::default(), ClassList::new("version-song")))
        .id();
    world.spawn((
        ChildOf(row),
        Node::default(),
        ClassList::new("version-artwork"),
        CatalogCover::new(hash, None),
        CatalogCoverCrop::default(),
        children![(CatalogCoverFallback, ds::button_icon(icon))],
    ));
    let body = world
        .spawn((ChildOf(row), Node::default(), ClassList::new("version-copy")))
        .id();
    copy(world, body, entry.basis.title.clone(), "version-song-title");
    copy(world, body, entry.basis.artist.clone(), "ordinary-track-notice");
    let release = album(world.resource::<I18n>(), entry);
    copy(world, body, release, "ordinary-track-notice");
}

pub(super) fn review_entry(world: &mut World, owner: Entity, parent: Entity, i18n: &I18n, entry: &Entry, shared: bool) {
    if !shared {
        song(world, owner, parent, entry);
    }
    if entry.locations.is_empty() {
        note(world, parent, edition_facts(i18n, entry));
        return;
    }
    let available = |path: &str| {
        details(world, owner)
            .flat_map(|d| &d.resources)
            .find(|file| file.local_path == path)
            .map(|file| file.availability)
    };
    let files: Vec<_> = entry
        .locations
        .iter()
        .map(|location| match location {
            Location::Local { path, .. } => available(path),
            _ => None,
        })
        .collect();
    let body = if files.len() > 1 {
        let label = if files.iter().all(Option::is_some) {
            let n = files
                .iter()
                .filter(|v| **v == Some(LocalFileAvailability::Available))
                .count();
            join(&[
                &count(i18n, "catalog-version-files", files.len()),
                &count(i18n, "catalog-version-available", n),
            ])
        } else {
            count(i18n, "music-detail-source-count", files.len())
        };
        let icons = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.clone();
        presentation::detail_collapsible(world, parent, &icons, "track_version_sources_trigger", label).1
    } else {
        parent
    };
    for (location, status) in entry.locations.iter().zip(files) {
        let file = world
            .spawn((ChildOf(body), Node::default(), ClassList::new("version-file")))
            .id();
        let line = world
            .spawn((ChildOf(file), Node::default(), ClassList::new("version-file-meta")))
            .id();
        let hint = match status {
            Some(LocalFileAvailability::Missing) => i18n.t("music-detail-file-missing"),
            Some(LocalFileAvailability::Unavailable) => i18n.t("music-detail-file-unavailable"),
            _ => String::new(),
        };
        copy(world, line, join(&[&audio(entry), &hint]), "version-strong");
        origin(world, line, i18n, location);
        if let Location::Local { path, .. } = location {
            copy(world, file, path.clone(), "ordinary-track-notice");
        }
    }
}
