use std::ops::Range;

use super::{
    CARD_DIMS_DESKTOP, CARD_DIMS_LIBRARY_FOLDER, CARD_DIMS_MOBILE, CardDimensions, DEFAULT_COLUMNS, ResolvedCardLayout,
};

pub(crate) fn card_dimensions(breakpoint: &crate::ui::viewport::ViewportSize) -> CardDimensions {
    if *breakpoint < crate::ui::viewport::ViewportSize::Medium {
        CARD_DIMS_MOBILE
    } else {
        CARD_DIMS_DESKTOP
    }
}

/// Fill the width using only occupied columns, like the catalog's auto-fit grid.
pub(crate) fn library_folder_layout(container_width: f32, total_count: usize) -> ResolvedCardLayout {
    let mut dims = CARD_DIMS_LIBRARY_FOLDER;
    let columns = calculate_columns(container_width, &dims).min(total_count.max(1));
    if container_width > 0.0 {
        dims.width = (container_width - dims.gap * (columns - 1) as f32) / columns as f32;
    }
    ResolvedCardLayout { columns, dims }
}

pub fn calculate_columns(container_width: f32, dims: &CardDimensions) -> usize {
    if container_width <= 0.0 {
        return DEFAULT_COLUMNS;
    }
    let cols = ((container_width + dims.gap) / (dims.width + dims.gap)).floor() as usize;
    cols.max(1)
}

/// 桌面标准卡片按最小宽度算出列数后，均分该行剩余宽度。
pub fn fluid_desktop_card_geometry(container_width: f32) -> CardDimensions {
    let mut dims = CARD_DIMS_DESKTOP;
    let columns = calculate_columns(container_width, &dims);
    if container_width > 0.0 {
        let gaps = dims.gap * columns.saturating_sub(1) as f32;
        dims.width = ((container_width - gaps) / columns as f32).max(CARD_DIMS_DESKTOP.width);
        // 正方形封面 + 14px 间距 + 两行文本。
        dims.height = dims.width + 48.0;
    }
    dims
}

pub fn locked_mobile_two_column_geometry(container_width: f32, gap: f32) -> Option<CardDimensions> {
    if container_width <= gap {
        return None;
    }
    let width = (container_width - gap) / 2.0;
    Some(CardDimensions {
        width,
        // 正方形封面 + 14px 间距 + 两行文本，和实际卡片内容保持一致。
        height: width + 48.0,
        gap,
        row_gap: gap,
    })
}

/// Catalog pages use distinct horizontal and vertical spacing, while retaining
/// the shared pool's visible-range and rebind lifecycle.
pub(crate) fn catalog_card_layout(
    viewport: &crate::ui::viewport::ViewportSize,
    container_width: f32,
    artist: bool,
) -> ResolvedCardLayout {
    use crate::ui::viewport::ViewportSize;
    let wide = *viewport >= ViewportSize::Small;
    let gap = if artist || wide { 16.0 } else { 12.0 };
    let columns = if artist {
        ((container_width + gap) / (208.0 + gap)).floor().max(1.0) as usize
    } else if wide {
        ((container_width + gap) / (144.0 + gap)).floor().max(1.0) as usize
    } else {
        2
    };
    let width = ((container_width - gap * columns.saturating_sub(1) as f32) / columns as f32).max(1.0);
    ResolvedCardLayout {
        columns,
        dims: CardDimensions {
            width,
            height: if artist { 56.0 } else { width + 51.14 },
            gap,
            row_gap: if artist {
                4.0
            } else if wide {
                24.0
            } else {
                20.0
            },
        },
    }
}

fn total_rows(total_count: usize, columns: usize) -> usize {
    if columns == 0 {
        return 0;
    }
    total_count.div_ceil(columns)
}

pub fn card_grid_content_height(total_count: usize, columns: usize, dims: &CardDimensions) -> f32 {
    let rows = total_rows(total_count, columns);
    if rows == 0 {
        return 0.0;
    }
    (dims.height + dims.row_gap) * rows as f32 - dims.row_gap
}

pub fn card_position(data_index: usize, columns: usize, dims: &CardDimensions) -> (f32, f32) {
    let row = data_index / columns;
    let col = data_index % columns;
    let top = (dims.height + dims.row_gap) * row as f32;
    let left = (dims.width + dims.gap) * col as f32;
    (top, left)
}

pub fn visible_card_range(
    scroll_y: f32,
    container_height: f32,
    columns: usize,
    total_count: usize,
    buffer_rows: usize,
    dims: &CardDimensions,
) -> Range<usize> {
    if total_count == 0 || container_height <= 0.0 || columns == 0 {
        return 0..0;
    }
    let row_height = dims.height + dims.row_gap;
    let first_visible_row = (scroll_y / row_height).floor() as usize;
    let first_row = first_visible_row.saturating_sub(buffer_rows);
    let visible_rows = (container_height / row_height).ceil() as usize + 1;
    let last_row = first_visible_row + visible_rows + buffer_rows;
    let start = first_row * columns;
    let end = ((last_row + 1) * columns).min(total_count);
    start..end
}

pub fn initial_card_visible_range(total_count: usize, columns: usize, dims: &CardDimensions) -> Range<usize> {
    let buffer_rows = 2usize;
    let estimated_height = 800.0;
    let row_height = dims.height + dims.row_gap;
    let visible_rows = (estimated_height / row_height).ceil() as usize + 1;
    let total_rows = (visible_rows + buffer_rows * 2).min(total_rows(total_count, columns));
    let end = (total_rows * columns).min(total_count);
    0..end
}

#[cfg(test)]
mod tests {
    use super::{fluid_desktop_card_geometry, locked_mobile_two_column_geometry};

    #[test]
    fn catalog_albums_use_reference_columns_and_independent_row_spacing() {
        use crate::ui::viewport::ViewportSize;
        let desktop = super::catalog_card_layout(&ViewportSize::Large, 1014.0, false);
        assert_eq!(desktop.columns, 6);
        assert!((desktop.dims.width - 155.66667).abs() < 0.001);
        let (top, left) = super::card_position(6, desktop.columns, &desktop.dims);
        assert!((top - 230.80667).abs() < 0.001);
        assert_eq!(left, 0.0);

        let mobile = super::catalog_card_layout(&ViewportSize::Compact, 348.0, false);
        assert_eq!(mobile.columns, 2);
        assert_eq!(mobile.dims.width, 168.0);
        let (top, left) = super::card_position(3, mobile.columns, &mobile.dims);
        assert!((top - 239.14).abs() < 0.001);
        assert_eq!(left, 180.0);
        assert!((super::card_grid_content_height(4, 2, &mobile.dims) - 458.28).abs() < 0.001);
    }

    #[test]
    fn catalog_artists_keep_dense_rows_across_viewports() {
        use crate::ui::viewport::ViewportSize;
        let desktop = super::catalog_card_layout(&ViewportSize::Large, 1014.0, true);
        assert_eq!(desktop.columns, 4);
        assert_eq!(desktop.dims.width, 241.5);
        assert_eq!(super::card_position(5, 4, &desktop.dims), (60.0, 257.5));
        assert_eq!(super::card_grid_content_height(18, 4, &desktop.dims), 296.0);

        let mobile = super::catalog_card_layout(&ViewportSize::Compact, 348.0, true);
        assert_eq!(mobile.columns, 1);
        assert_eq!(mobile.dims.width, 348.0);
        assert_eq!(super::card_grid_content_height(18, 1, &mobile.dims), 1076.0);
        let visible = super::visible_card_range(600.0, 120.0, 1, 18, 0, &mobile.dims);
        assert_eq!(visible, 10..14);
    }

    #[test]
    fn desktop_cards_fill_each_computed_column() {
        let dims = fluid_desktop_card_geometry(960.0);

        assert_eq!(dims.width, 222.0);
        assert_eq!(dims.height, 270.0);
        assert_eq!(dims.gap, 24.0);
    }

    #[test]
    fn locked_mobile_two_column_geometry_tracks_square_cover_and_text_height() {
        let dims = locked_mobile_two_column_geometry(348.0, 12.0).expect("locked dims");

        assert_eq!(dims.width, 168.0);
        assert_eq!(dims.height, 216.0);
        assert_eq!(dims.gap, 12.0);
    }

    #[test]
    fn locked_mobile_two_column_geometry_rejects_non_positive_width() {
        assert!(locked_mobile_two_column_geometry(0.0, 12.0).is_none());
    }

    #[test]
    fn locked_mobile_two_column_geometry_covers_mobile_width_matrix() {
        for container_width in [360.0, 375.0, 390.0, 412.0] {
            let dims = locked_mobile_two_column_geometry(container_width, 12.0).expect("locked dims");

            assert_eq!(dims.width, (container_width - 12.0) / 2.0);
            assert_eq!(dims.height, dims.width + 48.0);
        }
    }
}
