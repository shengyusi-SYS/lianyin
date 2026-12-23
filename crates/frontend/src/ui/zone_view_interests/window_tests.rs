use super::*;
use crate::ui::widget::pooled_music_list::{
    MusicListDataSource, MusicListFilter, MusicListItem, MusicListSources, PlaylistTrackBinding, PooledMusicData,
    sync_music_list_projection,
};
use bevy::ecs::system::{RunSystemOnce, SystemState};
use lianyin_share::structs::music::{MusicId, MusicMeta};

fn entry(index: usize) -> MusicListEntryId {
    uuid::Uuid::from_u128(index as u128 + 1).into()
}

fn item(index: usize) -> MusicListItem {
    let id: MusicId = uuid::Uuid::from_u128(index as u128 + 1000).into();
    MusicListItem {
        music: MusicMeta {
            id: id.clone(),
            title: if index % 2 == 0 { "keep" } else { "other" }.into(),
            ..default()
        },
        playlist_track: Some(PlaylistTrackBinding {
            live_source: None,
            playlist_id: "synthetic-queue".into(),
            entry_id: entry(index),
            music_id: id,
        }),
        ..default()
    }
}

fn source(world: &mut World, range: std::ops::Range<usize>, query: &str) -> Entity {
    let owner = world
        .spawn((
            MusicListDataSource {
                items: range.map(item).collect(),
                fully_loaded: true,
                ..default()
            },
            MusicListFilter { query: query.into() },
        ))
        .id();
    world.run_system_once(sync_music_list_projection).unwrap();
    owner
}

fn bind(world: &mut World, owner: Entity, slots: std::ops::Range<usize>) {
    let old = world
        .query_filtered::<Entity, With<ui_widget::PooledListItem>>()
        .iter(world)
        .collect::<Vec<_>>();
    for row in old {
        world.despawn(row);
    }
    let data = world
        .run_system_once(move |sources: MusicListSources| {
            slots
                .clone()
                .map(|slot| (slot, sources.display_item(owner, slot).unwrap().clone()))
                .collect::<Vec<_>>()
        })
        .unwrap();
    for (slot, mut data) in data {
        // The system under test reads the actual source/projection mapping.
        // This metadata deliberately has a different effective catalog ID.
        data.music.id = uuid::Uuid::from_u128(slot as u128 + 10000).into();
        world.spawn((
            ChildOf(owner),
            ui_widget::PooledListItem { data_index: Some(slot) },
            PooledMusicData(data),
        ));
    }
}

fn window(world: &mut World, owner: Entity) -> Vec<MusicListEntryId> {
    world
        .run_system_once(
            move |rows: Query<(Entity, &ui_widget::PooledListItem, &PooledMusicData)>, sources: MusicListSources| {
                queue_entry_window(owner, &rows, &sources)
            },
        )
        .unwrap()
}

#[test]
fn neighboring_bound_rows_keep_one_observation_window_and_all_visible_entries() {
    // T1: real ECS source, projection and bound row inputs. No backend/IO.
    let mut world = World::new();
    let owner = source(&mut world, 0..400, "");
    bind(&mut world, owner, 140..150);
    let before = window(&mut world, owner);
    bind(&mut world, owner, 150..160);
    let after = window(&mut world, owner);
    assert_eq!(
        after, before,
        "moving ten neighboring rows must not restart observation"
    );
    assert!(after.len() <= 256);
    assert!((140..160).all(|index| after.contains(&entry(index))));
    bind(&mut world, owner, 100..300);
    let wide = window(&mut world, owner);
    assert_eq!(wide.len(), 256);
    assert!((100..300).all(|index| wide.contains(&entry(index))));
    bind(&mut world, owner, 380..390);
    let tail = window(&mut world, owner);
    assert!((380..390).all(|index| tail.contains(&entry(index))));
    assert_eq!(tail.len(), 144, "the trailing window only uses loaded source entries");
}

#[test]
fn observation_window_uses_filtered_entry_order_and_excludes_another_owner() {
    let mut world = World::new();
    let owner = source(&mut world, 0..400, "keep");
    bind(&mut world, owner, 140..150);
    let target = crate::zone_test_support::target("observed");
    let active = Some((owner, 1, &target, "queue"));
    let mut windows = SystemState::<QueueEntryWindows>::new(&mut world);
    let entries = |windows: &mut SystemState<QueueEntryWindows>, world: &mut World, active| {
        windows.get_mut(world).unwrap().update(active).unwrap().entries.clone()
    };
    let actual = entries(&mut windows, &mut world, active);
    assert!((280..300).step_by(2).all(|index| actual.contains(&entry(index))));
    assert!(
        !actual.contains(&entry(281)),
        "filtered-out entries are not part of this display window"
    );
    assert_eq!(entries(&mut windows, &mut world, active), actual);
    bind(&mut world, owner, 25..35);
    let scrolled = entries(&mut windows, &mut world, active);
    assert!((50..70).step_by(2).all(|index| scrolled.contains(&entry(index))));
    assert_ne!(scrolled, actual);
    let other = source(&mut world, 800..803, "");
    bind(&mut world, other, 0..2);
    assert!(entries(&mut windows, &mut world, active).is_empty());
    let other_active = Some((other, 2, &target, "other queue"));
    assert_eq!(
        entries(&mut windows, &mut world, other_active),
        vec![entry(800), entry(801), entry(802)]
    );
    assert!(windows.get_mut(&mut world).unwrap().update(None).is_none());
    assert_eq!(
        entries(&mut windows, &mut world, other_active),
        vec![entry(800), entry(801), entry(802)]
    );
}
