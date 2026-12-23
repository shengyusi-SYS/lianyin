//! A paint-only projection driven by the existing player display clock.
mod paint;

use super::super::{PlayerPagePane, PlayerPagePaneState, preferences::Preferences, state, theme::PlayerTextColors};
use super::{LyricLine, LyricsDocumentBody, PlayerLyricsPrimaryText, PlayerLyricsState, PlayerLyricsViewport};
use bevy::{prelude::*, ui::UiSystems};
use std::time::Duration;

pub(in crate::ui::view::player) fn install(app: &mut App) {
    app.init_resource::<VisibleWords>().add_systems(
        PostUpdate,
        update_visible_words
            .after(UiSystems::PostLayout)
            .run_if(state::player_page_active),
    );
    paint::install(app);
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Window {
    start: u64,
    end: u64,
    latest_end: u64,
    block: usize,
    line: usize,
}

/// Start order and prefix maxima handle simultaneous vocals, including a
/// backing voice that continues after the lead has moved on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct TimedLines(Vec<Window>);

impl TimedLines {
    pub(super) fn from_body(body: &LyricsDocumentBody) -> Self {
        let LyricsDocumentBody::Synced(blocks) = body else {
            return Self::default();
        };
        let mut windows = Vec::new();
        for (block, group) in blocks.iter().enumerate() {
            for (line, vocal) in group.lines.iter().enumerate() {
                if vocal.cues.is_empty()
                    || vocal.cues.iter().any(|c| {
                        c.byte_start >= c.byte_end
                            || !vocal.text.is_char_boundary(c.byte_start as usize)
                            || !vocal.text.is_char_boundary(c.byte_end as usize)
                    })
                    || vocal
                        .cues
                        .windows(2)
                        .any(|pair| pair[0].start_ms > pair[1].start_ms || pair[0].byte_end > pair[1].byte_start)
                {
                    continue;
                }
                let end = vocal.end_ms.or(group.effective_end_ms).unwrap_or(u64::MAX);
                windows.push(Window {
                    start: vocal.start_ms,
                    end,
                    latest_end: end,
                    block,
                    line,
                });
            }
        }
        windows.sort_by_key(|w| w.start);
        let mut latest = 0;
        for window in &mut windows {
            latest = latest.max(window.end);
            window.latest_end = latest;
        }
        Self(windows)
    }

    fn active(&self, ms: u64) -> impl Iterator<Item = &Window> {
        let started = &self.0[..self.0.partition_point(|w| w.start <= ms)];
        let first = started.partition_point(|w| w.latest_end <= ms);
        started[first..].iter().filter(move |w| ms < w.end)
    }
}

#[derive(Default)]
struct SweepClock {
    last_ms: Option<u64>,
    tick: u128,
}

impl SweepClock {
    fn sample(&mut self, elapsed: Duration, ms: u64, playing: bool) -> Option<u64> {
        // Cap real-time refreshes regardless of playback speed. Never integrate frame deltas.
        let tick = elapsed.as_nanos() * 30 / 1_000_000_000;
        if self
            .last_ms
            .is_some_and(|old| old == ms || (playing && ms > old && self.tick == tick))
        {
            return None;
        }
        self.tick = tick;
        self.last_ms = Some(ms);
        Some(ms)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Portion {
    start: usize,
    end: usize,
    progress: f32,
}

impl Portion {
    fn at(line: &LyricLine, position: u64) -> Self {
        let count = line.cues.partition_point(|cue| cue.start_ms <= position);
        let Some(index) = count.checked_sub(1) else {
            return Self::default();
        };
        let cue = &line.cues[index];
        let Some(end_ms) = cue.end_ms.filter(|end| *end > position) else {
            // A start-only tag gives no basis for guessing a duration.
            let end = if count == line.cues.len() {
                line.text.len()
            } else {
                cue.byte_end as usize
            };
            return Self {
                start: end,
                end,
                progress: 0.0,
            };
        };
        Self {
            start: cue.byte_start as usize,
            end: cue.byte_end as usize,
            progress: (position - cue.start_ms) as f32 / (end_ms - cue.start_ms) as f32,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct LinePaint {
    entity: Entity,
    portion: Portion,
    sung: LinearRgba,
    upcoming: LinearRgba,
}

#[derive(Default, Resource)]
struct VisibleWords(Vec<LinePaint>);

fn update_visible_words(
    state: Res<PlayerLyricsState>,
    preferences: Res<Preferences>,
    pane: Res<PlayerPagePaneState>,
    time: Res<Time<Real>>,
    theme: Query<&PlayerTextColors>,
    viewport: Query<(&ComputedNode, &UiGlobalTransform, &InheritedVisibility), With<PlayerLyricsViewport>>,
    layout: Query<(&ComputedNode, &UiGlobalTransform, &InheritedVisibility), With<PlayerLyricsPrimaryText>>,
    mut colors: Query<&mut TextColor, With<PlayerLyricsPrimaryText>>,
    mut clock: Local<SweepClock>,
    mut next: Local<Vec<LinePaint>>,
    mut current: ResMut<VisibleWords>,
) {
    next.clear();
    if preferences.value.word_lyrics
        && pane.active == PlayerPagePane::Lyrics
        && state.layout.is_some()
        && let Some(document) = &state.document
        && !document.timing.0.is_empty()
        && let LyricsDocumentBody::Synced(blocks) = &document.body
        && let Some((position, playing)) = state.word_position
        && let Ok((view, view_transform, visibility)) = viewport.single()
        && visibility.get()
        && !view.is_empty()
        && let Ok(text) = theme.single()
    {
        // The visible player progress bar already asks for 30 Hz. No extra wakeups.
        _ = clock.sample(time.elapsed(), position, playing);
        let ms = clock.last_ms.unwrap_or(position);
        let bounds = Rect::from_center_size(view_transform.translation, view.size());
        for window in document.timing.active(ms) {
            let Some(&entity) = state
                .ui_mount
                .lines
                .get(window.block)
                .and_then(|g| g.primary.get(window.line))
            else {
                continue;
            };
            let Ok((node, transform, visible)) = layout.get(entity) else {
                continue;
            };
            if !visible.get()
                || node.is_empty()
                || bounds
                    .intersect(Rect::from_center_size(transform.translation, node.size()))
                    .is_empty()
            {
                continue;
            }
            next.push(LinePaint {
                entity,
                portion: Portion::at(&blocks[window.block].lines[window.line], ms),
                sung: text.accent,
                upcoming: text.muted,
            });
        }
    } else {
        clock.last_ms = None;
    }
    if *next == current.0 {
        return;
    }
    // Bevy retains rendered glyphs across frames. Invalidate only the paint
    // for changed and departing voices, keeping the shaped text untouched.
    for paint in next.iter().filter(|p| !current.0.contains(p)).chain(
        current
            .0
            .iter()
            .filter(|old| !next.iter().any(|p| p.entity == old.entity)),
    ) {
        if let Ok(mut color) = colors.get_mut(paint.entity) {
            color.set_changed();
        }
    }
    std::mem::swap(&mut current.0, &mut next);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lyrics_timing_tracks_vocals_across_the_lead_boundary() {
        let parsed = super::super::tests::timed_fixture();
        let data = LyricsDocumentBody::Synced(super::super::lyric_blocks(&parsed.lines, 18_000));
        let windows = TimedLines::from_body(&data);
        assert_eq!(windows.active(3_500).count(), 2);
        let voice = windows.active(4_500).next().unwrap();
        assert_eq!((voice.block, voice.line), (0, 1));
        assert_eq!(windows.active(5_500).count(), 0);
        let LyricsDocumentBody::Synced(blocks) = &data else {
            unreachable!()
        };
        let line = &blocks[2].lines[0];
        let portion = Portion::at(line, 8_000);
        assert_eq!(&line.text[portion.start..portion.end], "轻轻地");
        assert_eq!(portion.progress, 0.5);
        let initial = &blocks[0].lines[0];
        assert_eq!(Portion::at(initial, 2_500).start, 3);
    }

    #[test]
    fn lyrics_sweep_follows_position_at_most_thirty_times_per_second() {
        let mut clock = SweepClock::default();
        let samples = (0..1000)
            .step_by(5)
            .filter_map(|ms| clock.sample(Duration::from_millis(ms), 2 * ms, true))
            .collect::<Vec<_>>();
        assert_eq!(samples.len(), 30);
        assert_eq!(samples[15], 1_000);
        assert_eq!(clock.sample(Duration::from_millis(999), 1_996, false), Some(1_996));
        assert_eq!(clock.sample(Duration::from_secs(2), 1_996, false), None);
        assert_eq!(clock.sample(Duration::from_secs(2), 375, false), Some(375));
        assert_eq!(clock.sample(Duration::from_secs(5), 3_375, true), Some(3_375));
        assert_eq!(clock.sample(Duration::from_secs(5), 250, true), Some(250));
    }
}
