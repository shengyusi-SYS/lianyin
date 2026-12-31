//! Reconcile the three upcoming entries by queue identity, not by their position.
use super::presentation::{art, label};
use super::*;
use lianyin_share::structs::zone_control::ZoneQueueWindow;

pub(super) fn load_preview(owner: Entity, container: Entity, key: Preview, name: Option<String>) -> AsyncTask {
    AsyncTask::spawn(async move |sender| {
        let mut commands = CommandQueue::default();
        let target = key.entry.target.clone();
        let queue_id = key.entry.queue_id.clone();
        let window: anyhow::Result<_> = async {
            let page = sender
                .get_zone_queue_window(GetZoneQueueWindowInvoke {
                    target: target.clone(),
                    queue_id: queue_id.clone(),
                    after_entry_id: Some(key.entry.entry_id.clone()),
                    expected_version: key.version.clone(),
                    offset: 0,
                    limit: 3,
                })
                .await?;
            if page.items.is_empty() {
                return Ok(None);
            }
            let title = match name {
                Some(name) => name,
                None => {
                    sender
                        .get_zone_queues(GetZoneQueuesInvoke { target })
                        .await?
                        .directory
                        .queues
                        .into_iter()
                        .find(|q| q.id == queue_id)
                        .ok_or_else(|| anyhow::anyhow!("Queue missing from directory"))?
                        .name
                }
            };
            Ok(Some((title, page)))
        }
        .await;
        commands.push(move |world: &mut World| {
            let Some(mut view) = world.get_mut::<Listening>(owner) else {
                return;
            };
            if view.preview.as_ref() != Some(&key) {
                return;
            }
            if let Err(error) = &window {
                debug!(%error, "Home queue preview unavailable");
                view.failed_preview = true;
            }
            let Ok(Some((title, page))) = window else {
                ui_widget::retained::sync(world, container, &[], owner);
                show(&mut world.get_mut::<Node>(container).unwrap(), false);
                return;
            };
            present(world, owner, container, title, page);
        });
        Ok(commands)
    })
}

#[derive(Component)]
struct Heading(String);

#[derive(Component)]
struct Upcoming {
    entry: ZoneEntryRef,
    version: ZoneQueueReadVersion,
    live: bool,
    music: MusicMeta,
}

fn present(world: &mut World, owner: Entity, container: Entity, name: String, page: ZoneQueueWindow) {
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<I18n>().clone();
    let allowed = world
        .resource::<PlayerStateCache>()
        .current_action_allowed(Permissions::ZONE_TRANSPORT);
    let mut order = Vec::with_capacity(1 + page.items.len());
    let header = ui_widget::retained::rows::<Heading>(world, container)
        .find_map(|(entity, heading)| (heading.0 == name).then_some(entity));
    let header = header.unwrap_or_else(|| {
        world
            .spawn((
                Heading(name.clone()),
                ds::button_root(ButtonKind::Ghost),
                Name::new("home-playing-queue"),
                Node::default(),
                PageLink::push(page_location(
                    R_PLAYLIST_DETAIL,
                    PageArgs::from([("id", page.queue_id.clone())]),
                )),
                children![
                    ds::button_icon(icons.list_music()),
                    (
                        ui_widget::flex_text_clip_node(),
                        Pickable::IGNORE,
                        children![label(name, "home-queue-name")]
                    ),
                    ds::button_icon(icons.chevron_right())
                ],
            ))
            .id()
    });
    order.push(header);
    for track in page.items {
        let next = Upcoming {
            entry: ZoneEntryRef {
                target: page.target.clone(),
                queue_id: page.queue_id.clone(),
                entry_id: track.entry_id,
            },
            version: page.version.clone(),
            live: track.live_source.is_some(),
            music: track.music,
        };
        let retained = ui_widget::retained::rows::<Upcoming>(world, container).find_map(|(row, old)| {
            (old.entry == next.entry && old.live == next.live && old.music == next.music).then_some(row)
        });
        let row = if let Some(row) = retained {
            // The transport checks the latest revision even if only the tail
            // of the queue changed and these three entries stayed visible.
            if let Some(mut current) = world.get_mut::<Upcoming>(row)
                && current.version != next.version
            {
                current.version = next.version;
            }
            row
        } else {
            let mut row = world.spawn((ListenAction { owner, caption: None }, entry(&next, &icons, &i18n), next));
            if !allowed {
                row.insert(InteractionDisabled);
            }
            row.id()
        };
        order.push(row);
    }
    ui_widget::retained::sync(world, container, &order, owner);
    show(&mut world.get_mut::<Node>(container).unwrap(), true);
}

fn entry(track: &Upcoming, icons: &SvgIconsArc, i18n: &I18n) -> impl Bundle + use<> {
    let live = track.live;
    let music = &track.music;
    let duration = if live {
        i18n.t("player-queue-live")
    } else {
        crate::ui::widget::pooled_music_list::music_duration(music)
    };
    let mut button = ds::button_root(ButtonKind::Ghost);
    button.3.add("home-preview-entry");
    (
        button,
        Node::default(),
        Name::new("home-queue-entry"),
        children![
            art(music.cover_hash.clone(), live, icons),
            (
                Node::default(),
                ClassList::new("home-entry-copy"),
                children![
                    label(
                        if music.title.is_empty() {
                            music.file_name.clone()
                        } else {
                            music.title.clone()
                        },
                        "home-entry-title"
                    ),
                    label(music.artist.clone(), "home-entry-artist")
                ]
            ),
            label(duration, "home-entry-time")
        ],
        observe(
            |ev: On<TapActivate>, mut commands: Commands, cache: Res<PlayerStateCache>, rows: Query<&Upcoming>| {
                let Ok(row) = rows.get(ev.entity) else { return };
                if cache.effective_current_target() != Some(&row.entry.target) {
                    return;
                }
                crate::ui::widget::pooled_music_list::select_queue_entry(
                    &mut commands,
                    &cache,
                    &row.entry.target,
                    &row.entry.queue_id,
                    &row.entry.entry_id,
                    &row.music,
                    Some(&row.version),
                );
            },
        ),
    )
}
