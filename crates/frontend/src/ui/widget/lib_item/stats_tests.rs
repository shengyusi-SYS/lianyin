#![cfg(test)]

use bevy::prelude::{App, Name, Text};
use lianyin_share::structs::{emit::LibraryScrapeStatsProgressMsg, library::RootLibraryScrapeStatsSnapshot};

use crate::ui::{
    ui_event::LibraryScrapeStatsProgressEvent,
    uses::scan_count::{RootStatKind, root_stat_value, root_stats_values, use_root_stat_value},
    view::library::tab_handlers::{RootLibraryStatsCache, on_library_scrape_stats_progress},
};

#[test]
fn lib_item_stats_renders_total_direct_completed_failed_in_fixed_order() {
    let snapshot = RootLibraryScrapeStatsSnapshot {
        root_library_id: "root".to_string(),
        total_count: 9,
        direct_count: 3,
        completed_count: 5,
        failed_count: 1,
        is_busy: false,
        can_manual_scan: true,
    };
    let values = root_stats_values(Some(&snapshot), 2);

    assert_eq!(values, [9, 3, 5, 1]);
    assert_eq!(root_stat_value(&snapshot, RootStatKind::Total), 9);
    assert_eq!(root_stat_value(&snapshot, RootStatKind::Direct), 3);
    assert_eq!(root_stat_value(&snapshot, RootStatKind::Completed), 5);
    assert_eq!(root_stat_value(&snapshot, RootStatKind::Failed), 1);
}

#[test]
fn lib_item_stats_keeps_children_count_and_scanning_text_separate() {
    let values = root_stats_values(None, 4);

    assert_eq!(values, [4, 4, 0, 0]);
}

#[test]
fn lib_item_stats_uses_fixed_semantic_color_tokens() {
    assert_eq!(RootStatKind::Total.text_token(), ui_widget::tokens::TEXT_PRIMARY);
    assert_eq!(RootStatKind::Direct.text_token(), ui_widget::tokens::TEXT_MUTED);
    assert_eq!(RootStatKind::Completed.text_token(), ui_widget::tokens::COLOR_SUCCESS);
    assert_eq!(RootStatKind::Failed.text_token(), ui_widget::tokens::COLOR_WARNING);
}

// T2: the observer event flow is the contract; pure value helpers cannot prove the marked UI leaf updates.
#[test]
fn root_stat_marker_receives_incremental_progress_update() {
    let mut app = App::new();
    app.init_resource::<RootLibraryStatsCache>()
        .add_observer(on_library_scrape_stats_progress);
    let entity = app
        .world_mut()
        .spawn(use_root_stat_value(
            5,
            "root".to_string(),
            RootStatKind::Completed,
            Name::new("root stat under test"),
        ))
        .id();

    app.world_mut()
        .trigger(LibraryScrapeStatsProgressEvent(LibraryScrapeStatsProgressMsg {
            snapshot: RootLibraryScrapeStatsSnapshot {
                root_library_id: "root".to_string(),
                total_count: 12,
                direct_count: 4,
                completed_count: 11,
                failed_count: 1,
                is_busy: true,
                can_manual_scan: false,
            },
            is_complete: false,
        }));

    assert_eq!(
        app.world().get::<Text>(entity).expect("updated root stat").as_str(),
        "11"
    );
}

// T1: production observers must keep equal leaves clean, update newly mounted
// leaves and apply real progress/style changes without touching layout.
#[test]
fn repeated_scan_progress_keeps_equal_nodes_clean_and_initializes_new_targets() {
    use crate::ui::{
        ui_event::{ScanProgress, ScanProgressType},
        uses::scan_count::{on_scan_progress, use_folder_count, use_folder_scan, use_music_count},
    };
    use bevy::prelude::*;
    use lianyin_share::structs::library::LibraryScanProcess;
    let mut app = App::new();
    app.init_resource::<RootLibraryStatsCache>()
        .add_observer(on_scan_progress)
        .add_observer(on_library_scrape_stats_progress);
    let music = app.world_mut().spawn(use_music_count(2, "root".into(), ())).id();
    let folder = app.world_mut().spawn(use_folder_count(3, "root".into(), ())).id();
    let scan = app
        .world_mut()
        .spawn(use_folder_scan(false, "root".into(), "扫描中…".into()))
        .id();
    let total = app
        .world_mut()
        .spawn(use_root_stat_value(2, "root".into(), RootStatKind::Total, ()))
        .id();
    let progress = |is_scanning| ScanProgress {
        t: ScanProgressType::Library(vec![LibraryScanProcess {
            library_id: "root".into(),
            music_count: 2,
            folder_count: 3,
            is_scanning,
            ..default()
        }]),
    };
    app.world_mut().clear_trackers();
    app.world_mut().trigger(progress(false));
    app.world_mut()
        .trigger(LibraryScrapeStatsProgressEvent(LibraryScrapeStatsProgressMsg {
            snapshot: RootLibraryScrapeStatsSnapshot {
                root_library_id: "root".into(),
                total_count: 2,
                ..default()
            },
            is_complete: false,
        }));
    for entity in [music, folder, scan, total] {
        assert!(
            !app.world().entity(entity).get_ref::<Text>().unwrap().is_changed(),
            "equal progress must not dirty Text"
        );
    }
    assert!(!app.world().entity(scan).get_ref::<TextFont>().unwrap().is_changed());
    assert!(!app.world().entity(scan).get_ref::<TextColor>().unwrap().is_changed());
    assert!(!app.world().entity(scan).get_ref::<Node>().unwrap().is_changed());
    let new_folder = app.world_mut().spawn(use_folder_count(0, "root".into(), ())).id();
    app.world_mut().trigger(progress(true));
    assert_eq!(app.world().get::<Text>(new_folder).unwrap().as_str(), "3");
    assert_eq!(app.world().get::<Text>(scan).unwrap().as_str(), "扫描中…");
    assert_eq!(
        app.world().get::<TextColor>(scan).unwrap().0,
        Color::Srgba(bevy::color::Srgba::rgb_u8(234, 179, 8))
    );
    app.world_mut().trigger(progress(false));
    assert_eq!(app.world().get::<Text>(scan).unwrap().as_str(), "");
    assert_eq!(
        app.world().get::<TextColor>(scan).unwrap().0,
        Color::Srgba(bevy::color::Srgba::rgb_u8(75, 85, 99))
    );
}

// T2: real external card factory and production notification consumers. Leaf tests
// cannot detect a card that omits the current count/status bindings.
#[test]
fn external_library_card_updates_count_and_catalog_status_without_rebuilding() {
    use crate::ui::{
        ui_event::{CatalogUpdateChanged, ScanProgress, ScanProgressType},
        uses::scan_count::{UiMusicCount, on_scan_progress},
        widget::catalog_update_dialog::{CatalogTargetStatus, CatalogUpdateDialogPlugin},
    };
    use bevy::prelude::*;
    use lianyin_share::structs::{
        catalog_metadata::{
            CatalogUpdateCounts, CatalogUpdatePhase, CatalogUpdateSource, CatalogUpdateTarget, CatalogUpdateView,
        },
        external_source::{ExternalLibrarySummary, ExternalSourceKind},
        library::*,
    };
    for kind in [ExternalSourceKind::WebDav, ExternalSourceKind::Navidrome] {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), CatalogUpdateDialogPlugin))
            .init_asset::<bevy_resvg::prelude::SvgAsset>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .add_observer(on_scan_progress);
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons: icons.clone() });
        let widget = super::WidgetLibItem::for_test(icons);
        let library = Library {
            meta: LibraryMeta {
                id: "external".into(),
                name: "Synthetic external source".into(),
                ..default()
            },
            stats: LibraryStats {
                music_count: 3,
                ..default()
            },
            private: LibraryPrivate {
                external: Some(ExternalLibrarySummary {
                    kind,
                    auto_update: true,
                    source_id: None,
                }),
                ..default()
            },
            ..default()
        };
        let card = app
            .world_mut()
            .spawn(widget.new_local(library, "Internal", &crate::i18n::build_i18n("en"), None))
            .id();
        app.update();
        let (count_entity, count) = app
            .world_mut()
            .query_filtered::<(Entity, &Text), With<UiMusicCount>>()
            .single(app.world())
            .expect("external card must expose its music count");
        assert_eq!(count.0, "3");
        let status_entity = app
            .world_mut()
            .query_filtered::<Entity, With<CatalogTargetStatus>>()
            .single(app.world())
            .expect("external card must expose catalog update status");
        let children: Vec<_> = app
            .world_mut()
            .query::<&Children>()
            .query(app.world())
            .iter_descendants(card)
            .collect();
        let mut update = CatalogUpdateView {
            operation_id: "operation".into(),
            request_id: "request".into(),
            target: CatalogUpdateTarget::Library("external".into()),
            display_name: "Synthetic external source".into(),
            source: CatalogUpdateSource::External {
                library_id: "external".into(),
            },
            revision: 1,
            phase: CatalogUpdatePhase::Fetching,
            counts: CatalogUpdateCounts::default(),
            enumeration_complete: false,
            failure: None,
            differences: vec![],
            failed_scopes: vec![],
        };
        app.world_mut().trigger(CatalogUpdateChanged(update.clone()));
        app.update();
        assert_eq!(app.world().get::<Text>(status_entity).unwrap().0, "Fetching metadata…");
        app.world_mut().trigger(ScanProgress {
            t: ScanProgressType::Library(vec![LibraryScanProcess {
                library_id: "external".into(),
                music_count: 5,
                is_scanning: false,
                ..default()
            }]),
        });
        update.revision = 2;
        update.phase = CatalogUpdatePhase::Finished;
        update.enumeration_complete = true;
        app.world_mut().trigger(CatalogUpdateChanged(update.clone()));
        app.update();
        assert_eq!(app.world().get::<Text>(count_entity).unwrap().0, "5");
        assert_eq!(
            app.world().get::<Text>(status_entity).unwrap().0,
            "Metadata update complete"
        );
        update.revision = 3;
        update.counts.failed = 1;
        app.world_mut().trigger(CatalogUpdateChanged(update));
        app.update();
        assert_eq!(
            app.world().get::<Text>(status_entity).unwrap().0,
            "Some metadata could not be updated"
        );
        let after: Vec<_> = app
            .world_mut()
            .query::<&Children>()
            .query(app.world())
            .iter_descendants(card)
            .collect();
        assert_eq!(after, children, "status updates must retain the card subtree");
    }
}
