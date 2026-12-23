#![cfg(test)]

use lianyin_share::structs::library::RootLibraryScrapeStatsSnapshot;

use super::{
    ActiveLibraryTab, LibraryScanButton,
    tab_handlers::{
        RootLibraryStatsCache, library_scan_button_disabled, replace_root_stats, replace_root_stats_cache,
        root_stats_for_library, should_fetch_initial_root_stats, update_root_stats,
    },
};
use bevy::{prelude::*, ui::InteractionDisabled};

fn snapshot(root_library_id: &str, can_manual_scan: bool, total_count: u64) -> RootLibraryScrapeStatsSnapshot {
    RootLibraryScrapeStatsSnapshot {
        root_library_id: root_library_id.to_string(),
        total_count,
        direct_count: 2,
        completed_count: 1,
        failed_count: 0,
        is_busy: !can_manual_scan,
        can_manual_scan,
    }
}

#[test]
fn page_scan_disables_topbar_button_when_no_scannable_root_exists() {
    let mut cache = RootLibraryStatsCache::default();
    replace_root_stats_cache(&mut cache, vec![snapshot("root", false, 4)]);

    assert!(library_scan_button_disabled(0, &cache));
}

#[test]
fn page_scan_disables_topbar_button_on_remote_tab_even_if_local_root_is_scannable() {
    let mut cache = RootLibraryStatsCache::default();
    replace_root_stats_cache(&mut cache, vec![snapshot("root", true, 4)]);

    assert!(library_scan_button_disabled(1, &cache));
}

#[test]
fn page_scan_rebuild_reads_stats_cache_and_keeps_root_stats_visible_after_lib_scrape_ready_changed() {
    let mut cache = RootLibraryStatsCache::default();
    replace_root_stats_cache(&mut cache, vec![snapshot("root", true, 8)]);

    let view = root_stats_for_library(&cache, "root").expect("cached root stats");
    assert_eq!(view.total_count, 8);
    assert!(view.can_manual_scan);
}

#[test]
fn page_scan_primes_empty_cache_from_initial_root_stats_query() {
    let mut cache = RootLibraryStatsCache::default();

    assert!(should_fetch_initial_root_stats(&cache));
    replace_root_stats_cache(&mut cache, vec![snapshot("root", true, 6)]);

    assert_eq!(cache.0.len(), 1);
    assert_eq!(cache.0["root"].total_count, 6);
}

#[test]
fn page_scan_existing_cache_skips_initial_root_stats_query() {
    let mut cache = RootLibraryStatsCache::default();
    replace_root_stats_cache(&mut cache, vec![snapshot("root", true, 6)]);

    assert!(!should_fetch_initial_root_stats(&cache));
}

// T2: bulk and single-root replies must update the same mounted leaves and buttons.
#[test]
fn page_scan_updates_busy_caption_and_all_buttons_from_the_same_snapshot() {
    use crate::ui::uses::scan_count::{RootStatKind, use_folder_scan, use_root_stat_value};
    let mut world = World::new();
    world.insert_resource(ActiveLibraryTab { index: 0 });
    let buttons = [
        world.spawn((LibraryScanButton, InteractionDisabled)).id(),
        world.spawn((LibraryScanButton, InteractionDisabled)).id(),
    ];
    let scan = world.spawn(use_folder_scan(false, "root".into(), "扫描中".into())).id();
    let count = world
        .spawn(use_root_stat_value(0, "root".into(), RootStatKind::Total, ()))
        .id();
    replace_root_stats(&mut world, vec![snapshot("root", true, 3), snapshot("other", false, 4)]);
    assert!(buttons.iter().all(|&id| world.get::<InteractionDisabled>(id).is_none()));
    assert_eq!(world.get::<Text>(count).unwrap().as_str(), "3");
    update_root_stats(&mut world, snapshot("root", false, 5));
    assert_eq!(world.get::<Text>(scan).unwrap().as_str(), "扫描中");
    assert_eq!(world.get::<Text>(count).unwrap().as_str(), "5");
    assert!(buttons.iter().all(|&id| world.get::<InteractionDisabled>(id).is_some()));
    assert_eq!(world.resource::<RootLibraryStatsCache>().0["other"].total_count, 4);
}
