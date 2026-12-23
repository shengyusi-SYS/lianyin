use lianyin_share::structs::{
    music::MusicMeta,
    music_list::{SortField, SortOrder},
    query::{AlbumSortField, ArtistSortField, MusicCursor},
};

use crate::search::build_script_sort_parts;

#[derive(Clone, Copy)]
enum TextField {
    Title,
    Artist,
    Album,
    AlbumArtist,
}

/// Directory rows expose keys directly. A selected edition may override tag
/// keys only. File identity, statistics and technical attributes stay on m.
#[derive(Clone, Copy)]
pub(crate) enum Columns {
    Bare,
    File,
    Track,
}

pub(crate) fn row_order_clause(prefix: Columns, sort_by: &SortField, sort_order: &SortOrder) -> String {
    order_clause(&row_order_terms(prefix, sort_by), sort_order)
}

pub(crate) fn row_sort_value_expr(prefix: Columns, sort_by: &SortField) -> String {
    row_sort_value_parts(prefix, sort_by).join(" || char(0) || ")
}

/// Keep the wire cursor packed, but let SQLite stop at the first unequal
/// component instead of formatting the entire key for every candidate.
pub(super) fn row_cursor_bound(
    prefix: Columns,
    sort_by: &SortField,
    order: &SortOrder,
    cursor: &MusicCursor,
    bindings: &mut Vec<rusqlite::types::Value>,
) -> String {
    let start = bindings.len() + 1;
    let mut keys = row_sort_value_parts(prefix, sort_by);
    let parts: Vec<_> = cursor.sort_value.splitn(keys.len() + 1, '\0').collect();
    if parts.len() == keys.len() {
        bindings.extend(
            parts
                .into_iter()
                .map(|part| rusqlite::types::Value::from(part.to_owned())),
        );
    } else {
        // An opaque boundary or a key containing the separator can only be
        // compared in its original form.
        keys = vec![keys.join(" || char(0) || ")];
        bindings.push(cursor.sort_value.clone().into());
    }
    keys.push(field_ref(prefix, "id"));
    bindings.push(cursor.id.to_string().into());
    if matches!(prefix, Columns::Track) {
        keys.push("COALESCE(t.member_id,0)".into());
        bindings.push(cursor.member_id.unwrap_or(0).into());
    }
    let op = if matches!(order, SortOrder::Asc) { ">" } else { "<" };
    let params = (start..=bindings.len()).map(|n| format!("?{n}")).collect::<Vec<_>>();
    format!("WHERE ({}) {op} ({})", keys.join(","), params.join(","))
}

pub(crate) fn row_sort_value_from_meta(meta: &MusicMeta, sort_by: &SortField) -> Option<String> {
    row_sort_value_parts_for_meta(meta, sort_by).map(|parts| parts.join("\0"))
}

/// Sort completed directory rows; their visible-member representative already owns the keys.
pub(crate) fn album_projection_order_clause(sort_by: &AlbumSortField, sort_order: &SortOrder) -> String {
    let terms = match sort_by {
        AlbumSortField::Name => {
            let mut terms = contract_terms(Columns::Bare, TextField::Album);
            terms.extend(contract_terms(Columns::Bare, TextField::AlbumArtist));
            terms.extend(stable_text_terms(&["album", "album_artist"]));
            terms
        }
        AlbumSortField::Artist => {
            let mut terms = contract_terms(Columns::Bare, TextField::AlbumArtist);
            terms.extend(contract_terms(Columns::Bare, TextField::Album));
            terms.extend(stable_text_terms(&["album_artist", "album"]));
            terms
        }
        AlbumSortField::TrackCount => {
            let mut terms = vec![integer_sort_term("track_count")];
            terms.extend(contract_terms(Columns::Bare, TextField::Album));
            terms.extend(contract_terms(Columns::Bare, TextField::AlbumArtist));
            terms.extend(stable_text_terms(&["album", "album_artist"]));
            terms
        }
    };
    order_clause(&terms, sort_order)
}

pub(crate) fn artist_projection_order_clause(sort_by: &ArtistSortField, sort_order: &SortOrder) -> String {
    let terms = match sort_by {
        ArtistSortField::Name => {
            let mut terms = contract_terms(Columns::Bare, TextField::Artist);
            terms.push(text_term("artist"));
            terms
        }
        ArtistSortField::TrackCount => {
            let mut terms = vec![integer_sort_term("track_count")];
            terms.extend(contract_terms(Columns::Bare, TextField::Artist));
            terms.push(text_term("artist"));
            terms
        }
    };
    order_clause(&terms, sort_order)
}

fn row_order_terms(prefix: Columns, sort_by: &SortField) -> Vec<String> {
    match sort_by {
        SortField::Title => {
            let mut terms = contract_terms(prefix, TextField::Title);
            terms.extend(contract_terms(prefix, TextField::Artist));
            terms.extend(contract_terms(prefix, TextField::Album));
            terms.extend(default_track_stability_terms(prefix));
            terms
        }
        SortField::Artist => {
            let mut terms = contract_terms(prefix, TextField::Artist);
            terms.extend(contract_terms(prefix, TextField::Album));
            terms.extend(contract_terms(prefix, TextField::Title));
            terms.extend(default_track_stability_terms(prefix));
            terms
        }
        SortField::Album => {
            let mut terms = contract_terms(prefix, TextField::Album);
            terms.extend(contract_terms(prefix, TextField::AlbumArtist));
            terms.push(field_ref(prefix, "disc_number"));
            terms.push(field_ref(prefix, "track_number"));
            terms.extend(contract_terms(prefix, TextField::Title));
            terms.push(field_ref(prefix, "id"));
            terms
        }
        SortField::Year => primary_numeric_then_title_terms(prefix, "year"),
        SortField::Duration => primary_numeric_then_title_terms(prefix, "duration_ms"),
        SortField::Genre => primary_text_then_title_terms(prefix, "genre"),
        SortField::ArtistLetter => primary_text_then_title_terms(prefix, "artist_letter"),
        SortField::PlayCount => primary_numeric_then_title_terms(prefix, "play_count"),
        SortField::DateAdded => {
            let mut terms = vec![field_ref(prefix, "id")];
            terms.extend(title_fallback_terms(prefix));
            terms
        }
        SortField::FileModified => primary_numeric_then_title_terms(prefix, "last_modified"),
        SortField::Random => primary_numeric_then_title_terms(prefix, "random_rank"),
        SortField::SortOrder => vec![field_ref(prefix, "id")],
    }
}

fn row_sort_value_parts(prefix: Columns, sort_by: &SortField) -> Vec<String> {
    match sort_by {
        SortField::Title => {
            let mut parts = contract_value_parts(prefix, TextField::Title);
            parts.extend(contract_value_parts(prefix, TextField::Artist));
            parts.extend(contract_value_parts(prefix, TextField::Album));
            parts.extend(default_track_stability_value_parts(prefix));
            parts
        }
        SortField::Artist => {
            let mut parts = contract_value_parts(prefix, TextField::Artist);
            parts.extend(contract_value_parts(prefix, TextField::Album));
            parts.extend(contract_value_parts(prefix, TextField::Title));
            parts.extend(default_track_stability_value_parts(prefix));
            parts
        }
        SortField::Album => {
            let mut parts = contract_value_parts(prefix, TextField::Album);
            parts.extend(contract_value_parts(prefix, TextField::AlbumArtist));
            parts.push(integer_sort_term(&field_ref(prefix, "disc_number")));
            parts.push(integer_sort_term(&field_ref(prefix, "track_number")));
            parts.extend(contract_value_parts(prefix, TextField::Title));
            parts.push(text_term(&field_ref(prefix, "id")));
            parts
        }
        SortField::Year => primary_numeric_then_title_value_parts(prefix, "year"),
        SortField::Duration => primary_numeric_then_title_value_parts(prefix, "duration_ms"),
        SortField::Genre => primary_text_then_title_value_parts(prefix, "genre"),
        SortField::ArtistLetter => primary_text_then_title_value_parts(prefix, "artist_letter"),
        SortField::PlayCount => primary_numeric_then_title_value_parts(prefix, "play_count"),
        SortField::DateAdded => {
            let mut parts = vec![text_term(&field_ref(prefix, "id"))];
            parts.extend(title_fallback_value_parts(prefix));
            parts
        }
        SortField::FileModified => primary_numeric_then_title_value_parts(prefix, "last_modified"),
        SortField::Random => primary_numeric_then_title_value_parts(prefix, "random_rank"),
        SortField::SortOrder => vec![text_term(&field_ref(prefix, "id"))],
    }
}

fn row_sort_value_parts_for_meta(meta: &MusicMeta, sort_by: &SortField) -> Option<Vec<String>> {
    let parts = match sort_by {
        SortField::Title => {
            let mut parts = contract_value_parts_for_text(&meta.title);
            parts.extend(contract_value_parts_for_text(&meta.artist));
            parts.extend(contract_value_parts_for_text(&meta.album));
            parts.extend(default_track_stability_value_parts_for_meta(meta));
            parts
        }
        SortField::Artist => {
            let mut parts = contract_value_parts_for_text(&meta.artist);
            parts.extend(contract_value_parts_for_text(&meta.album));
            parts.extend(contract_value_parts_for_text(&meta.title));
            parts.extend(default_track_stability_value_parts_for_meta(meta));
            parts
        }
        SortField::Album => {
            let mut parts = contract_value_parts_for_text(&meta.album);
            parts.extend(contract_value_parts_for_text(&meta.album_artist));
            parts.push(format!("{:020}", meta.disc_number));
            parts.push(format!("{:020}", meta.track_number));
            parts.extend(contract_value_parts_for_text(&meta.title));
            parts.push(meta.id.to_string());
            parts
        }
        SortField::Year => primary_numeric_then_title_value_parts_for_meta(meta.year as u64, meta),
        SortField::Duration => primary_numeric_then_title_value_parts_for_meta(meta.duration_ms as u64, meta),
        SortField::Genre => primary_text_then_title_value_parts_for_meta(&meta.genre, meta),
        SortField::ArtistLetter => primary_text_then_title_value_parts_for_meta(&meta.artist_letter, meta),
        SortField::PlayCount => primary_numeric_then_title_value_parts_for_meta(0, meta),
        SortField::FileModified => return None,
        SortField::DateAdded | SortField::Random | SortField::SortOrder => {
            let mut parts = vec![meta.id.to_string()];
            parts.extend(title_fallback_value_parts_for_meta(meta));
            parts
        }
    };
    Some(parts)
}

fn primary_numeric_then_title_terms(prefix: Columns, field: &str) -> Vec<String> {
    let mut terms = vec![field_ref(prefix, field)];
    terms.extend(title_fallback_terms(prefix));
    terms
}

fn primary_numeric_then_title_value_parts(prefix: Columns, field: &str) -> Vec<String> {
    let mut parts = vec![integer_sort_term(&field_ref(prefix, field))];
    parts.extend(title_fallback_value_parts(prefix));
    parts
}

fn primary_text_then_title_terms(prefix: Columns, field: &str) -> Vec<String> {
    let mut terms = vec![field_ref(prefix, field)];
    terms.extend(title_fallback_terms(prefix));
    terms
}

fn primary_text_then_title_value_parts(prefix: Columns, field: &str) -> Vec<String> {
    let mut parts = vec![text_term(&field_ref(prefix, field))];
    parts.extend(title_fallback_value_parts(prefix));
    parts
}

fn primary_numeric_then_title_value_parts_for_meta(primary: u64, meta: &MusicMeta) -> Vec<String> {
    let mut parts = vec![format!("{:020}", primary)];
    parts.extend(title_fallback_value_parts_for_meta(meta));
    parts
}

fn primary_text_then_title_value_parts_for_meta(primary: &str, meta: &MusicMeta) -> Vec<String> {
    let mut parts = vec![primary.to_lowercase()];
    parts.extend(title_fallback_value_parts_for_meta(meta));
    parts
}

fn title_fallback_terms(prefix: Columns) -> Vec<String> {
    let mut terms = contract_terms(prefix, TextField::Title);
    terms.extend(contract_terms(prefix, TextField::Artist));
    terms.extend(contract_terms(prefix, TextField::Album));
    terms.extend(default_track_stability_terms(prefix));
    terms
}

fn title_fallback_value_parts(prefix: Columns) -> Vec<String> {
    let mut parts = contract_value_parts(prefix, TextField::Title);
    parts.extend(contract_value_parts(prefix, TextField::Artist));
    parts.extend(contract_value_parts(prefix, TextField::Album));
    parts.extend(default_track_stability_value_parts(prefix));
    parts
}

fn title_fallback_value_parts_for_meta(meta: &MusicMeta) -> Vec<String> {
    let mut parts = contract_value_parts_for_text(&meta.title);
    parts.extend(contract_value_parts_for_text(&meta.artist));
    parts.extend(contract_value_parts_for_text(&meta.album));
    parts.extend(default_track_stability_value_parts_for_meta(meta));
    parts
}

fn default_track_stability_terms(prefix: Columns) -> Vec<String> {
    vec![
        field_ref(prefix, "disc_number"),
        field_ref(prefix, "track_number"),
        field_ref(prefix, "id"),
    ]
}

fn default_track_stability_value_parts(prefix: Columns) -> Vec<String> {
    vec![
        integer_sort_term(&field_ref(prefix, "disc_number")),
        integer_sort_term(&field_ref(prefix, "track_number")),
        text_term(&field_ref(prefix, "id")),
    ]
}

fn default_track_stability_value_parts_for_meta(meta: &MusicMeta) -> Vec<String> {
    vec![
        format!("{:020}", meta.disc_number),
        format!("{:020}", meta.track_number),
        meta.id.to_string(),
    ]
}

fn contract_terms(prefix: Columns, field: TextField) -> Vec<String> {
    let base = field_name(field);
    vec![
        field_ref(prefix, &format!("{base}_sort_key")),
        field_ref(prefix, &format!("{base}_script_bucket")),
        field_ref(prefix, &format!("{base}_script_local_key")),
    ]
}

fn contract_value_parts(prefix: Columns, field: TextField) -> Vec<String> {
    let base = field_name(field);
    vec![
        text_term(&field_ref(prefix, &format!("{base}_sort_key"))),
        integer_sort_term(&field_ref(prefix, &format!("{base}_script_bucket"))),
        text_term(&field_ref(prefix, &format!("{base}_script_local_key"))),
    ]
}

fn contract_value_parts_for_text(raw: &str) -> Vec<String> {
    let parts = build_script_sort_parts(raw);
    vec![
        parts.sort_key,
        format!("{:020}", parts.script_bucket.as_i64()),
        parts.script_local_key,
    ]
}

fn stable_text_terms(fields: &[&str]) -> Vec<String> {
    fields.iter().map(|field| text_term(field)).collect()
}

fn order_clause(terms: &[String], sort_order: &SortOrder) -> String {
    let dir = match sort_order {
        SortOrder::Asc => "ASC",
        SortOrder::Desc => "DESC",
    };
    terms
        .iter()
        .map(|term| format!("{term} {dir}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn field_ref(prefix: Columns, field: &str) -> String {
    match prefix {
        Columns::Bare => field.to_owned(),
        Columns::Track | Columns::File
            if field.starts_with("title_")
                || field.starts_with("artist_")
                || field.starts_with("album_")
                || matches!(field, "disc_number" | "track_number") =>
        {
            format!("COALESCE(ek.{field},m.{field})")
        }
        _ => format!("m.{field}"),
    }
}

fn text_term(expr: &str) -> String {
    format!("COALESCE({expr}, '')")
}

fn integer_sort_term(expr: &str) -> String {
    format!("printf('%020lld', COALESCE({expr}, 0))")
}

fn field_name(field: TextField) -> &'static str {
    match field {
        TextField::Title => "title",
        TextField::Artist => "artist",
        TextField::Album => "album",
        TextField::AlbumArtist => "album_artist",
    }
}
