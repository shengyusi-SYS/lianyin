use super::{ArtistCredit, CatalogIdentifier, CatalogIdentifierKind, CatalogMetadata, I18n, MetadataGroup};
use serde_json::Value;

fn display_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        Value::Array(values) => values
            .iter()
            .map(display_value)
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>()
            .join(" · "),
        Value::Object(values) => values
            .iter()
            .map(|(key, value)| format!("{key}: {}", display_value(value)))
            .collect::<Vec<_>>()
            .join("; "),
        value => value.to_string(),
    }
}

// Keep an absent side visible when the incoming/current counterpart has a value.
fn paired_value(value: &str, other: &str, i18n: &I18n) -> String {
    if value.is_empty() && !other.is_empty() {
        i18n.t("catalog-update-empty")
    } else {
        value.to_owned()
    }
}

fn identifier_changes(values: &[CatalogIdentifier], other: &[CatalogIdentifier], i18n: &I18n) -> String {
    if values == other {
        return String::new();
    }
    // Show only changed evidence; equal identifiers add no decision information.
    // A pure order/multiplicity change is still part of group_value. In that
    // case show the ordered evidence rather than two identical empty summaries.
    let membership_changed = values.iter().any(|id| !other.contains(id)) || other.iter().any(|id| !values.contains(id));
    let changed = values
        .iter()
        .filter(|id| !membership_changed || !other.contains(id))
        .map(|id| {
            let key = match id.kind {
                CatalogIdentifierKind::Artist => "catalog-update-id-artist",
                CatalogIdentifierKind::Release => "catalog-update-id-release",
                CatalogIdentifierKind::ReleaseGroup => "catalog-update-id-release-group",
                CatalogIdentifierKind::Recording => "catalog-update-id-recording",
                CatalogIdentifierKind::ReleaseTrack => "catalog-update-id-release-track",
            };
            format!("{} ({}): {}", i18n.t(key), id.authority, id.value)
        })
        .collect::<Vec<_>>();
    if changed.is_empty() {
        i18n.t("catalog-update-no-distinct-identifiers")
    } else {
        changed.join(" · ")
    }
}

fn credit_value(credit: &ArtistCredit, other: &ArtistCredit, i18n: &I18n) -> String {
    if credit == &ArtistCredit::default() && other == &ArtistCredit::default() {
        return String::new();
    }
    let mut lines = Vec::new();
    let display = paired_value(&credit.display, &other.display, i18n);
    if !display.is_empty() {
        lines.push(display);
    }
    for (index, member) in credit.members.iter().enumerate() {
        let counterpart = other.members.get(index);
        let name = if member.name.is_empty() {
            i18n.t("catalog-update-empty")
        } else {
            member.name.clone()
        };
        let mut parts = vec![format!("{}. {name}", index + 1)];
        for (key, value, opposing) in [
            (
                "catalog-update-sort-name",
                member.sort_name.as_str(),
                counterpart.map(|m| m.sort_name.as_str()).unwrap_or_default(),
            ),
            (
                "catalog-update-join-phrase",
                member.join_phrase.as_str(),
                counterpart.map(|m| m.join_phrase.as_str()).unwrap_or_default(),
            ),
        ] {
            if value != opposing {
                // Quotes make spaces and an explicitly empty join phrase visible.
                parts.push(format!("{}: {:?}", i18n.t(key), value));
            }
        }
        let ids = identifier_changes(
            &member.identifiers,
            counterpart.map(|m| m.identifiers.as_slice()).unwrap_or_default(),
            i18n,
        );
        if !ids.is_empty() {
            parts.push(format!("{}: {ids}", i18n.t("catalog-update-identifiers")));
        }
        lines.push(parts.join("; "));
    }
    if credit.members.is_empty() && !other.members.is_empty() {
        lines.push(format!(
            "{}: {}",
            i18n.t("catalog-update-artists"),
            i18n.t("catalog-update-empty")
        ));
    }
    let unassigned = identifier_changes(&credit.unassigned_identifiers, &other.unassigned_identifiers, i18n);
    if !unassigned.is_empty() {
        lines.push(format!(
            "{}: {unassigned}",
            i18n.t("catalog-update-unassigned-identifiers")
        ));
    }
    lines.join("\n")
}

pub(super) fn metadata_value(
    metadata: &CatalogMetadata,
    other: &CatalogMetadata,
    group: MetadataGroup,
    i18n: &I18n,
) -> String {
    let labeled = |values: Vec<(&str, String)>| {
        values
            .into_iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(key, value)| format!("{}: {value}", i18n.t(key)))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let number = |value: u32| if value == 0 { String::new() } else { value.to_string() };
    match group {
        MetadataGroup::Artist => {
            let mut values = vec![
                ("music-detail-artist", metadata.meta.artist.clone()),
                ("catalog-update-artists", metadata.meta.artists.join(" · ")),
            ];
            values.push((
                "catalog-update-credit",
                credit_value(&metadata.meta.artist_credit, &other.meta.artist_credit, i18n),
            ));
            labeled(values)
        }
        MetadataGroup::Release => {
            let release = &metadata.meta.release;
            let counterpart = &other.meta.release;
            labeled(vec![
                ("music-detail-album", metadata.meta.album.clone()),
                ("music-detail-album-artist", metadata.meta.album_artist.clone()),
                ("music-detail-track", number(metadata.meta.track_number)),
                ("music-detail-disc", number(metadata.meta.disc_number)),
                ("music-detail-year", number(u32::from(metadata.meta.year))),
                (
                    "catalog-update-credit",
                    credit_value(&release.credit, &counterpart.credit, i18n),
                ),
                (
                    "catalog-update-version",
                    paired_value(&release.version, &counterpart.version, i18n),
                ),
                (
                    "catalog-update-release-date",
                    paired_value(&release.release_date, &counterpart.release_date, i18n),
                ),
                (
                    "catalog-update-original-date",
                    paired_value(&release.original_date, &counterpart.original_date, i18n),
                ),
                (
                    "catalog-update-track-total",
                    paired_value(
                        &release.track_total.map(|n| n.to_string()).unwrap_or_default(),
                        &counterpart.track_total.map(|n| n.to_string()).unwrap_or_default(),
                        i18n,
                    ),
                ),
                (
                    "catalog-update-disc-total",
                    paired_value(
                        &release.disc_total.map(|n| n.to_string()).unwrap_or_default(),
                        &counterpart.disc_total.map(|n| n.to_string()).unwrap_or_default(),
                        i18n,
                    ),
                ),
                (
                    "catalog-update-identifiers",
                    identifier_changes(&release.identifiers, &counterpart.identifiers, i18n),
                ),
            ])
        }
        MetadataGroup::Credits => labeled(vec![
            ("music-detail-composer", metadata.detail.composer.clone()),
            ("music-detail-lyricist", metadata.detail.lyricist.clone()),
        ]),
        MetadataGroup::Language => labeled(vec![
            ("music-detail-language", metadata.detail.language.clone()),
            (
                "catalog-update-guessed-language",
                metadata.detail.guess_language.clone(),
            ),
        ]),
        _ => metadata
            .group_value(group)
            .map(|value| display_value(&value))
            .unwrap_or_else(|_| i18n.t("catalog-update-value-unavailable")),
    }
}
