//! Home card layout and actions. Playback and preview reads stay with the parent.
use super::*;

pub(super) fn label(text: String, class: &'static str) -> impl Bundle {
    (
        Text::new(text),
        TextLayout::no_wrap(),
        ClassList::new(class),
        Node::default(),
        Pickable::IGNORE,
    )
}

pub(super) fn art(hash: String, live: bool, icons: &SvgIconsArc) -> impl Bundle + use<> {
    (
        ClassList::new("home-artwork"),
        Node::default(),
        CatalogCover::new(hash, None),
        CatalogCoverCrop::default(),
        Pickable::IGNORE,
        children![(
            CatalogCoverFallback,
            if live { icons.radio() } else { icons.music() },
            Node::default(),
            ThemeTextColor(tokens::TEXT_MUTED),
            Pickable::IGNORE
        )],
    )
}

fn wrapped_text(binding: Binding, text: &str, frame: &'static str, style: &'static str) -> impl Bundle + use<> {
    (
        ClassList::new(frame),
        Node::default(),
        Pickable::IGNORE,
        children![(
            binding,
            Text::new(text),
            TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
            ClassList::new(style),
            Pickable::IGNORE
        )],
    )
}

pub(super) fn current_content(
    owner: Entity,
    state: &Current,
    action: &'static str,
    allowed: bool,
    icons: &SvgIconsArc,
    i18n: &I18n,
) -> impl Bundle + use<> {
    let like = state.kind.like.then(|| {
        (
            ds::icon_button_root(i18n.t("player-like"), ButtonKind::Ghost),
            like::CurrentMusicLikeButton,
            Node::default(),
            Name::new("home-like"),
            children![
                (
                    icons.heart(),
                    like::CurrentMusicLikeIconOutline,
                    TextColor::default(),
                    ClassList::new("home-heart"),
                    Node::default(),
                    Pickable::IGNORE
                ),
                (
                    icons.heart_filled(),
                    like::CurrentMusicLikeIconFilled,
                    TextColor::default(),
                    ClassList::new("home-heart liked"),
                    Node::default(),
                    Pickable::IGNORE,
                    Visibility::Hidden
                )
            ],
        )
    });
    let mut play = ds::button_root(ButtonKind::Primary);
    play.3.add("home-play");
    let mut cover = ds::button_root(ButtonKind::Ghost);
    cover.3.add("home-record");
    let disabled = !allowed;
    let content = play_content(action, icons, i18n);
    children![
        (
            cover,
            Name::new("home-player"),
            Node::default(),
            PageLink::push(page_location(R_PLAYER, PageArgs::new())),
            children![
                (ClassList::new("home-disc"), Node::default(), Pickable::IGNORE),
                (
                    Binding(owner, Field::Cover),
                    art(state.cover.to_owned(), state.kind.live, icons)
                )
            ]
        ),
        (
            ClassList::new("home-listening-copy"),
            Node::default(),
            children![
                (
                    ClassList::new("home-listening-meta"),
                    Node::default(),
                    children![
                        (
                            ClassList::new("home-zone"),
                            Node::default(),
                            children![
                                ds::button_icon(icons.audio_lines()),
                                (
                                    Binding(owner, Field::Zone),
                                    label(state.zone.to_owned(), "home-zone-name")
                                )
                            ]
                        ),
                        wrapped_text(
                            Binding(owner, Field::Title),
                            state.title,
                            "home-title-box",
                            "home-title"
                        ),
                        wrapped_text(
                            Binding(owner, Field::Caption),
                            &state.caption,
                            "home-byline-box",
                            "home-byline"
                        )
                    ]
                ),
                (
                    ClassList::new("home-listening-actions"),
                    Node::default(),
                    Children::spawn((
                        SpawnWith(move |items: &mut ChildSpawner| {
                            let mut button = items.spawn((
                                play,
                                Name::new("home-play"),
                                Node::default(),
                                observe(|_: On<TapActivate>, mut commands: Commands| commands.trigger(CtrlPlay)),
                                ListenAction {
                                    owner,
                                    caption: Some(action),
                                },
                                content,
                            ));
                            if disabled {
                                button.insert(InteractionDisabled);
                            }
                        }),
                        SpawnIter(like.into_iter())
                    ))
                )
            ]
        )
    ]
}

pub(super) fn first_use(icons: &SvgIconsArc, i18n: &I18n, local: bool) -> impl Bundle + use<> {
    let pair = (!local).then(|| {
        (
            ds::labelled_button(i18n.t("home-connect"), ButtonKind::Secondary, Some(icons.link())),
            settings_network_link(),
        )
    });
    children![(
        Node::default(),
        ClassList::new("home-welcome"),
        children![
            ds::button_icon(icons.music()),
            label(i18n.t("home-welcome"), "home-welcome-title"),
            (
                Node::default(),
                ClassList::new("home-welcome-buttons"),
                Children::spawn((
                    Spawn((
                        ds::labelled_button(
                            i18n.t("home-action-add-library"),
                            ButtonKind::Primary,
                            Some(icons.folder_plus())
                        ),
                        observe(|event: On<TapActivate>, mut commands: Commands| commands.trigger(
                            ChooseLibrarySource {
                                owner: event.event_target()
                            }
                        ))
                    )),
                    SpawnIter(pair.into_iter())
                ))
            )
        ]
    )]
}

pub(super) fn ready_content(
    total: u64,
    first: Option<MusicMeta>,
    allowed: bool,
    icons: &SvgIconsArc,
    i18n: &I18n,
) -> impl Bundle + use<> {
    let mut args = FluentArgs::new();
    args.set("count", total as i64);
    let play = first.filter(|_| allowed).map(|music| {
        (
            ds::icon_button_root(i18n.t("home-play"), ButtonKind::Primary),
            Node::default(),
            children![ds::button_icon(icons.play_filled())],
            observe(
                move |_: On<TapActivate>, mut commands: Commands, cache: Option<Res<PlayerStateCache>>| {
                    crate::ui::view::music::play_personal_tracks(&mut commands, cache.as_deref(), &music);
                },
            ),
        )
    });
    Children::spawn((
        Spawn((
            ds::button_root(ButtonKind::Ghost),
            Node::default(),
            PageLink::push(page_location(R_SONGS, PageArgs::new())),
            children![
                label(i18n.t("home-my-music"), "home-ready-title"),
                label(i18n.t_args("music-index-track-count", &args), "home-zone-name"),
                ds::button_icon(icons.chevron_right())
            ],
        )),
        SpawnIter(play.into_iter()),
    ))
}
