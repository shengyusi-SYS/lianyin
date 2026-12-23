//! Stable page composition. Business markers live on the actual shared widgets.
use super::*;
use crate::plugin::svg_icon::SvgIconsArc;
use crate::ui::widget::audio_overlay;
use bevy_flair::prelude::*;
use ui_widget::design_system::{self as ds, ButtonKind};

#[derive(Component, Default, Clone)]
pub(super) struct CoverLayer;

#[derive(Component, Default, Clone)]
pub(super) struct EmptyState;

pub(super) fn page(icons: &SvgIconsArc, i18n: &I18n) -> impl Scene {
    bsn! {
        Children [
            scene::Background Name::new("player-scene-background") Pickable::IGNORE
            Node { position_type:PositionType::Absolute, width:percent(100), height:percent(100) }
            ZIndex(0)
            -- panels::AppearanceAnchor Node::default() Pickable::IGNORE
            Name::new("player-appearance-anchor")
            -- PlayerPageContent Node::default() ClassList::new("player-content") ZIndex(1)
            Name::new("player_page_content")
            Children [
                @chrome::header(icons, i18n)
                -- PlayerPageBody Node::default() ClassList::new("player-body")
                Name::new("player_page_body")
                Children [
                    CoverLayer Node::default() ClassList::new("player-focus")
                    Children [
                        PlayerPageCoverColumn Node::default() ClassList::new("player-cover-column")
                        Name::new("player_page_cover_column") Children [@chrome::cover()]
                        -- @chrome::identity(icons,i18n)
                    ]
                    -- @lyrics_view(icons, i18n)
                    -- @empty_state(i18n)
                ]
                -- @chrome::footer(icons, i18n)
            ]
        ]
    }
}

fn empty_state(i18n: &I18n) -> impl Scene {
    let title = i18n.t("player-no-current-song");
    let caption = audio_overlay::Caption::EmptyTitle(title.clone());
    let hint = i18n.t("player-no-current-song-hint");
    bsn! {
        EmptyState Name::new("player-empty") Node { display:Display::None } ClassList::new("player-empty")
        Children [
            Text::new(title) ClassList::new("player-empty-title") ~{caption}
            -- Text::new(hint) ClassList::new("player-empty-hint")
        ]
    }
}

fn lyrics_view(icons: &SvgIconsArc, i18n: &I18n) -> impl Scene {
    bsn! {
        chrome::LyricsView Node::default() ClassList::new("player-lyrics-view")
        Name::new("player-lyrics-view")
        Children [
            Node::default() ClassList::new("player-track-lockup") Children [
                @ds::icon_button(i18n.t("player-return-cover"), (), ButtonKind::Ghost)
                chrome::Action::Cover ClassList::new("button ghost icon-button player-return-cover") Name::new("player-return-cover")
                Children [
                    chrome::Thumbnail ImageNode::default() Node::default()
                    ClassList::new("player-thumbnail") Pickable::IGNORE
                ]
                -- Node::default() ClassList::new("player-lockup-copy") Children [
                    Node::default() ClassList::new("player-lockup-title-clip") Children [
                        chrome::LockupTitle lyrics::Typeface::Title Text::default() ClassList::new("player-lockup-title")
                        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter)
                    ]
                    -- chrome::LockupArtist Text::default() ClassList::new("player-lockup-artist")
                ]
                -- @ds::icon_button(i18n.t("player-lyrics-resume-follow"), bsn_list!{@chrome::icon(icons.navigation())}, ButtonKind::Ghost)
                lyrics::PlayerLyricsFollowButton Visibility::Hidden bevy::ui::InteractionDisabled
                ClassList::new("button ghost icon-button player-lyrics-action")
                Name::new("player-lyrics-follow") on(lyrics::on_player_lyrics_resume_follow_requested)
                -- lyrics::TranslationControl Node { display:Display::None }
            ]
            -- lyrics::PlayerLyricsSection Node::default() ClassList::new("player-lyrics-section")
            Name::new("player_page_lyrics_section")
            Children [
                Node::default() ClassList::new("player-lyrics-pane") Name::new("player_page_lyrics_pane")
                Children [
                    lyrics::PlayerLyricsViewport ui_widget::EnhancedScroll
                    ScrollPosition(Vec2::ZERO) Node::default() ClassList::new("player-lyrics-scroll")
                    on(lyrics::on_player_lyrics_user_scroll)
                    Children [
                        lyrics::PlayerLyricsContent Node::default() ClassList::new("player-lyrics-content")
                        Name::new("player_page_lyrics_content")
                    ]
                ]
            ]
        ]
    }
}
