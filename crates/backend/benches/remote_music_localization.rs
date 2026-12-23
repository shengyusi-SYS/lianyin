//! Remote-music localization benchmark for the production batch implementation.
//!
//! Replay the recorded legacy baseline from commit `3802b0bf`; current HEAD only
//! exposes fixture-v2 scenarios with source-qualified aliases and unknown full
//! keys. Both template preparation and timed samples use the production batch
//! entry. Each sample receives an independent SQLite copy. Fixture v1 measured
//! legacy metadata-hash reuse and its recorded timings are not comparable.
//!
//! Examples:
//! `cargo bench -p lianyin-backend --features benchmarks --bench remote_music_localization -- optimized_mixed_10000`
//! `cargo bench -p lianyin-backend --features benchmarks --bench remote_music_localization -- optimized_idempotent_10000`

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use iroh::SecretKey;
use lianyin_backend::db::RemoteMusicLocalizationInput;
use lianyin_backend::db::sqlite_store::SqliteStore;
use lianyin_share::structs::music::{Music, MusicId, MusicMeta, MusicPrivate, ScrapeStatus};
use lianyin_share::structs::request::SharedMusicSummary;
use lianyin_share::structs::sharing::{MusicOrigin, RemoteSource};
use rand::SeedableRng;
use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use serde::Deserialize;
use tempfile::TempDir;
use uuid::Uuid;

const SAMPLE_COUNT: usize = 3;
const MANIFEST_JSON: &str = include_str!("fixtures/remote_music_localization_v2.json");

#[derive(Clone, Debug, Deserialize)]
struct FixtureManifest {
    version: u32,
    seed: u64,
    endpoint_id: String,
    profiles: HashMap<String, FixtureProfile>,
}

#[derive(Clone, Debug, Deserialize)]
struct FixtureProfile {
    slots: usize,
    new_slots: usize,
    reused_slots: usize,
    requested_resolved_different_slots: usize,
    duplicate_slots: usize,
    multi_artist_slots: usize,
    artist_cardinality: usize,
    album_cardinality: usize,
}

#[derive(Clone)]
struct Fixture {
    profile: FixtureProfile,
    endpoint_id: String,
    ordered_ids: Vec<MusicId>,
    summaries: HashMap<MusicId, SharedMusicSummary>,
    existing_music: Vec<Music>,
    expected_local_by_requested: HashMap<MusicId, MusicId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScenarioKind {
    Mixed,
    Idempotent,
}

impl ScenarioKind {
    fn label(self) -> &'static str {
        match self {
            Self::Mixed => "mixed",
            Self::Idempotent => "idempotent",
        }
    }
}

#[derive(Clone, Debug)]
struct Scenario {
    name: String,
    profile_name: String,
    kind: ScenarioKind,
}

struct PreparedTemplate {
    _dir: TempDir,
    path: PathBuf,
}

struct SampleDb {
    store: SqliteStore,
    _dir: TempDir,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("remote music localization benchmark failed: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let scenario = parse_scenario()?;
    let manifest: FixtureManifest = serde_json::from_str(MANIFEST_JSON).context("parse fixture manifest")?;
    ensure!(manifest.version == 2, "unsupported fixture manifest version");
    run_scenario(&manifest, &scenario)
}

fn run_scenario(manifest: &FixtureManifest, scenario: &Scenario) -> Result<()> {
    let profile = manifest
        .profiles
        .get(&scenario.profile_name)
        .cloned()
        .ok_or_else(|| anyhow!("fixture profile {} is missing", scenario.profile_name))?;
    validate_profile(&profile)?;
    let fixture = build_fixture(manifest, profile)?;
    let template = prepare_template(&fixture, scenario.kind)?;

    println!(
        "benchmark={} manifest_version={} seed={} slots={} new_slots={} reused_slots={} requested_resolved_different_slots={} duplicate_slots={} multi_artist_slots={}",
        scenario.name,
        manifest.version,
        manifest.seed,
        fixture.profile.slots,
        fixture.profile.new_slots,
        fixture.profile.reused_slots,
        fixture.profile.requested_resolved_different_slots,
        fixture.profile.duplicate_slots,
        fixture.profile.multi_artist_slots,
    );

    run_optimized_samples(&scenario.name, &template, &fixture, scenario.kind)?;
    Ok(())
}

fn run_optimized_samples(
    benchmark_name: &str,
    template: &PreparedTemplate,
    fixture: &Fixture,
    kind: ScenarioKind,
) -> Result<()> {
    let inputs = optimized_inputs(fixture)?;
    let mut samples = Vec::with_capacity(SAMPLE_COUNT);
    for sample_index in 1..=SAMPLE_COUNT {
        let sample = open_sample(&template.path, fixture)?;
        // Read the pre-existing identity assignment before the timed mutation.
        // Comparing only with aliases read after the call would be circular.
        let before = if kind == ScenarioKind::Idempotent {
            let requested = fixture.ordered_ids.iter().map(MusicId::as_str).collect::<Vec<_>>();
            Some(
                sample
                    .store
                    .get_local_ids_by_remote_ids(&fixture.endpoint_id, &requested)?,
            )
        } else {
            None
        };
        let started_at = Instant::now();
        let outcome = sample
            .store
            .localize_remote_music_batch(&fixture.endpoint_id, &inputs)?;
        let elapsed = started_at.elapsed();
        validate_optimized_outcome(fixture, &outcome.local_music_ids)?;
        validate_ordered_mapping(&sample.store, fixture, &outcome.local_music_ids)?;
        if let Some(before) = &before {
            for (requested, actual) in fixture.ordered_ids.iter().zip(&outcome.local_music_ids) {
                ensure!(
                    before.get(requested.as_str()) == Some(actual),
                    "idempotent batch replaced a persisted identity"
                );
            }
        }
        println!(
            "benchmark={} engine=optimized kind={} sample={} elapsed_ms={} resolved_slots={} unique_local_ids={}",
            benchmark_name,
            kind.label(),
            sample_index,
            elapsed.as_millis(),
            outcome.local_music_ids.len(),
            outcome.local_music_ids.iter().collect::<HashSet<_>>().len(),
        );
        samples.push(elapsed);
    }
    print_optimized_benchmark_summary(benchmark_name, samples)
}

fn print_optimized_benchmark_summary(benchmark_name: &str, mut samples: Vec<Duration>) -> Result<()> {
    ensure!(samples.len() == SAMPLE_COUNT, "benchmark sample count drifted");
    samples.sort_unstable();
    let median = samples[SAMPLE_COUNT / 2];
    println!(
        "benchmark={} engine=optimized sample_count={} median_ms={} samples_ms={}",
        benchmark_name,
        SAMPLE_COUNT,
        median.as_millis(),
        samples
            .iter()
            .map(|duration| duration.as_millis().to_string())
            .collect::<Vec<_>>()
            .join(","),
    );
    Ok(())
}

fn optimized_inputs(fixture: &Fixture) -> Result<Vec<RemoteMusicLocalizationInput>> {
    fixture
        .ordered_ids
        .iter()
        .map(|requested_id| {
            let summary = fixture
                .summaries
                .get(requested_id)
                .ok_or_else(|| anyhow!("missing synthetic summary for optimized input"))?;
            ensure!(summary.requested_music_id == *requested_id);
            Ok(RemoteMusicLocalizationInput {
                requested_music_id: summary.requested_music_id.clone(),
                resolved_music_id: summary.resolved_music_id.clone(),
                meta: summary.meta.clone(),
            })
        })
        .collect()
}

fn validate_optimized_outcome(fixture: &Fixture, local_music_ids: &[MusicId]) -> Result<()> {
    ensure!(local_music_ids.len() == fixture.profile.slots);
    ensure!(
        local_music_ids.iter().collect::<HashSet<_>>().len() == fixture.summaries.len(),
        "optimized batch produced an unexpected local identity count"
    );
    Ok(())
}

fn parse_scenario() -> Result<Scenario> {
    let requested = std::env::args()
        .skip(1)
        .find(|argument| !argument.starts_with('-'))
        .ok_or_else(|| {
            anyhow!("scenario required: optimized_mixed_1000, optimized_mixed_10000, or optimized_idempotent_10000")
        })?;
    let (kind, profile_name) = match requested.as_str() {
        "optimized_mixed_1000" => (ScenarioKind::Mixed, "1000"),
        "optimized_mixed_10000" => (ScenarioKind::Mixed, "10000"),
        "optimized_idempotent_10000" => (ScenarioKind::Idempotent, "10000"),
        _ => bail!("unknown benchmark scenario: {requested}"),
    };
    Ok(Scenario {
        name: requested,
        profile_name: profile_name.to_string(),
        kind,
    })
}

fn validate_profile(profile: &FixtureProfile) -> Result<()> {
    ensure!(profile.new_slots + profile.reused_slots == profile.slots);
    ensure!(profile.duplicate_slots <= profile.reused_slots);
    ensure!(profile.requested_resolved_different_slots <= profile.reused_slots - profile.duplicate_slots);
    ensure!(
        profile.duplicate_slots
            <= profile.reused_slots - profile.duplicate_slots - profile.requested_resolved_different_slots
    );
    ensure!(profile.multi_artist_slots <= profile.new_slots);
    ensure!(profile.artist_cardinality > 0);
    ensure!(profile.album_cardinality > 0);
    Ok(())
}

fn build_fixture(manifest: &FixtureManifest, profile: FixtureProfile) -> Result<Fixture> {
    let mut ordered_ids = Vec::with_capacity(profile.slots);
    let mut summaries = HashMap::with_capacity(profile.slots - profile.duplicate_slots);
    let mut existing_music = Vec::with_capacity(profile.reused_slots - profile.duplicate_slots);
    let mut duplicate_sources = Vec::with_capacity(profile.duplicate_slots);
    let mut expected_local_by_requested = HashMap::new();

    for index in 0..profile.new_slots {
        let requested_id = fixture_music_id(1, index);
        let meta = fixture_meta(
            &profile,
            requested_id.clone(),
            index,
            index < profile.multi_artist_slots,
        );
        summaries.insert(
            requested_id.clone(),
            SharedMusicSummary {
                catalog_metadata: None,
                known_empty_groups: Vec::new(),
                requested_music_id: requested_id.clone(),
                resolved_music_id: requested_id.clone(),
                meta,
            },
        );
        ordered_ids.push(requested_id);
    }

    for index in 0..profile.requested_resolved_different_slots {
        let requested_id = fixture_music_id(2, index);
        let resolved_id = fixture_music_id(3, index);
        let meta = fixture_meta(&profile, resolved_id.clone(), profile.new_slots + index, false);
        summaries.insert(
            requested_id.clone(),
            SharedMusicSummary {
                catalog_metadata: None,
                known_empty_groups: Vec::new(),
                requested_music_id: requested_id.clone(),
                resolved_music_id: resolved_id.clone(),
                meta: meta.clone(),
            },
        );
        let local_id = fixture_music_id(4, index);
        expected_local_by_requested.insert(requested_id.clone(), local_id.clone());
        ordered_ids.push(requested_id);
        existing_music.push(existing_music_for_summary(
            &manifest.endpoint_id,
            local_id,
            resolved_id,
            meta,
        ));
    }

    let reused_same_unique =
        profile.reused_slots - profile.requested_resolved_different_slots - profile.duplicate_slots;
    for index in 0..reused_same_unique {
        let requested_id = fixture_music_id(5, index);
        let meta = fixture_meta(
            &profile,
            requested_id.clone(),
            profile.new_slots + profile.requested_resolved_different_slots + index,
            false,
        );
        summaries.insert(
            requested_id.clone(),
            SharedMusicSummary {
                catalog_metadata: None,
                known_empty_groups: Vec::new(),
                requested_music_id: requested_id.clone(),
                resolved_music_id: requested_id.clone(),
                meta: meta.clone(),
            },
        );
        ordered_ids.push(requested_id.clone());
        if duplicate_sources.len() < profile.duplicate_slots {
            duplicate_sources.push(requested_id.clone());
        }
        let local_id = fixture_music_id(6, index);
        expected_local_by_requested.insert(requested_id.clone(), local_id.clone());
        existing_music.push(existing_music_for_summary(
            &manifest.endpoint_id,
            local_id,
            requested_id,
            meta,
        ));
    }
    ensure!(duplicate_sources.len() == profile.duplicate_slots);
    ordered_ids.extend(duplicate_sources);
    ensure!(ordered_ids.len() == profile.slots);

    let mut rng = StdRng::seed_from_u64(manifest.seed ^ profile.slots as u64);
    ordered_ids.shuffle(&mut rng);

    Ok(Fixture {
        profile,
        endpoint_id: manifest.endpoint_id.clone(),
        ordered_ids,
        summaries,
        existing_music,
        expected_local_by_requested,
    })
}

fn fixture_music_id(tag: u16, index: usize) -> MusicId {
    let value = ((tag as u128) << 112) | (index as u128 + 1);
    Uuid::from_u128(value).into()
}

fn fixture_meta(profile: &FixtureProfile, id: MusicId, index: usize, multi_artist: bool) -> MusicMeta {
    let artist_index = index % profile.artist_cardinality;
    let artist = format!("Synthetic Artist {artist_index:04}");
    let mut artists = vec![artist.clone()];
    if multi_artist {
        artists.push(format!(
            "Synthetic Guest {:04}",
            (artist_index + 17) % profile.artist_cardinality
        ));
    }
    MusicMeta {
        id,
        hash: String::new(),
        artist_credit: Default::default(),
        release: Default::default(),
        content_key: None,
        cover_hash: format!("synthetic-cover-{:06}", index % 2048),
        album_cover_hash: format!("synthetic-album-cover-{:06}", index % profile.album_cardinality),
        title: format!("Synthetic Track {index:08}"),
        artist,
        artists,
        album: format!("Synthetic Album {:05}", index % profile.album_cardinality),
        album_artist: format!("Synthetic Album Artist {:04}", artist_index),
        quality: "lossless".to_string(),
        size: 30_000_000 + index as u64,
        duration_ms: 180_000 + (index % 120_000) as u32,
        source: "synthetic-fixture".to_string(),
        track_number: (index % 30 + 1) as u32,
        disc_number: (index % 3 + 1) as u32,
        year: (2000 + index % 25) as u16,
        genre: format!("Synthetic Genre {}", index % 12),
        artist_letter: "S".to_string(),
        origin_type: "Remote".to_string(),
        file_name: String::new(),
    }
}

fn existing_music_for_summary(
    endpoint_id: &str,
    local_id: MusicId,
    resolved_id: MusicId,
    mut meta: MusicMeta,
) -> Music {
    meta.id = local_id;
    Music {
        meta,
        private: MusicPrivate {
            origin: MusicOrigin::Remote {
                endpoints: vec![RemoteSource {
                    endpoint_id: endpoint_id.to_owned(),
                    remote_id: resolved_id,
                }],
            },
            scrape_status: ScrapeStatus::Completed,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn prepare_template(fixture: &Fixture, kind: ScenarioKind) -> Result<PreparedTemplate> {
    let dir = tempfile::Builder::new()
        .prefix("lianyin-remote-localization-template-")
        .tempdir()
        .context("create template directory")?;
    let mixed_path = dir.path().join("mixed.db");
    let store = SqliteStore::new(&mixed_path, SecretKey::generate().public())?;
    for chunk in fixture.existing_music.chunks(2000) {
        store.batch_insert_music(chunk.to_vec())?;
    }
    checkpoint_and_close(store, &mixed_path)?;

    if kind == ScenarioKind::Mixed {
        return Ok(PreparedTemplate {
            _dir: dir,
            path: mixed_path,
        });
    }

    let idempotent_path = dir.path().join("idempotent.db");
    copy_database(&mixed_path, &idempotent_path)?;
    let store = SqliteStore::new(&idempotent_path, SecretKey::generate().public())?;
    let outcome = store.localize_remote_music_batch(&fixture.endpoint_id, &optimized_inputs(fixture)?)?;
    validate_optimized_outcome(fixture, &outcome.local_music_ids)?;
    validate_ordered_mapping(&store, fixture, &outcome.local_music_ids)?;
    checkpoint_and_close(store, &idempotent_path)?;
    Ok(PreparedTemplate {
        _dir: dir,
        path: idempotent_path,
    })
}

fn checkpoint_and_close(store: SqliteStore, path: &Path) -> Result<()> {
    drop(store);
    let connection = rusqlite::Connection::open(path)?;
    connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    drop(connection);
    let wal_path = sqlite_sidecar_path(path, "-wal");
    if wal_path.exists() {
        ensure!(
            fs::metadata(&wal_path)?.len() == 0,
            "non-empty WAL remains after checkpoint"
        );
    }
    Ok(())
}

fn sqlite_sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", path.display()))
}

fn copy_database(source: &Path, destination: &Path) -> Result<()> {
    fs::copy(source, destination).with_context(|| {
        format!(
            "copy SQLite snapshot from {} to {}",
            source.display(),
            destination.display()
        )
    })?;
    Ok(())
}

fn open_sample(template: &Path, fixture: &Fixture) -> Result<SampleDb> {
    let dir = tempfile::Builder::new()
        .prefix("lianyin-remote-localization-sample-")
        .tempdir()
        .context("create sample directory")?;
    let path = dir.path().join("sample.db");
    copy_database(template, &path)?;
    let store = SqliteStore::new(&path, SecretKey::generate().public())?;
    warm_store(&store, fixture)?;
    Ok(SampleDb { store, _dir: dir })
}

fn warm_store(store: &SqliteStore, fixture: &Fixture) -> Result<()> {
    let remote_ids = fixture
        .ordered_ids
        .iter()
        .take(32)
        .map(MusicId::as_str)
        .collect::<Vec<_>>();
    let _ = store.get_local_ids_by_remote_ids(&fixture.endpoint_id, &remote_ids)?;
    Ok(())
}

fn validate_ordered_mapping(store: &SqliteStore, fixture: &Fixture, local_music_ids: &[MusicId]) -> Result<()> {
    ensure!(local_music_ids.len() == fixture.ordered_ids.len());

    let mut aliases = Vec::with_capacity(fixture.summaries.len() * 2);
    let mut seen_aliases = HashSet::new();
    for summary in fixture.summaries.values() {
        for alias in [&summary.requested_music_id, &summary.resolved_music_id] {
            if seen_aliases.insert(alias.as_str()) {
                aliases.push(alias.as_str());
            }
        }
    }
    let alias_index = store.get_local_ids_by_remote_ids(&fixture.endpoint_id, &aliases)?;

    let unique_local_ids = local_music_ids
        .iter()
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let music_index = store
        .get_list_music(unique_local_ids)?
        .into_iter()
        .map(|music| (music.meta.id.clone(), music))
        .collect::<HashMap<_, _>>();

    let mut first_slot_by_requested = HashMap::new();
    for (requested_id, local_id) in fixture.ordered_ids.iter().zip(local_music_ids) {
        let summary = fixture
            .summaries
            .get(requested_id)
            .ok_or_else(|| anyhow!("missing summary for ordered requested ID"))?;
        if let Some(first_local_id) = first_slot_by_requested.insert(requested_id, local_id) {
            ensure!(
                first_local_id == local_id,
                "duplicate requested slots resolved to different local IDs"
            );
        }
        ensure!(
            alias_index.get(summary.requested_music_id.as_str()) == Some(local_id),
            "requested alias does not resolve to ordered local ID"
        );
        ensure!(
            alias_index.get(summary.resolved_music_id.as_str()) == Some(local_id),
            "resolved alias does not resolve to ordered local ID"
        );
        let persisted = music_index
            .get(local_id)
            .ok_or_else(|| anyhow!("ordered local ID is missing from music table"))?;
        ensure!(
            persisted.meta.title == summary.meta.title,
            "ordered local ID has unexpected adopted metadata"
        );
        if let Some(expected) = fixture.expected_local_by_requested.get(requested_id) {
            ensure!(
                expected == local_id,
                "source-qualified reuse replaced a known local identity"
            );
        }
    }
    Ok(())
}
