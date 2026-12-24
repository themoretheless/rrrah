//! Screen-space layout for the library browser.
//!
//! Every rectangle is in physical pixels, origin at the top-left, so the
//! renderer and the hit-testing code share one geometry model. All of this is
//! pure arithmetic and is tested without a GPU or a window.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

mod review;
mod settings;

#[cfg(test)]
mod tests;

pub use review::{DuplicateAction, DuplicateLayout, LaneSpec, LanesLayout, duplicate_layout_in};
pub use settings::{SettingsHit, SettingsLayout};

/// Height of the title/filter bar at the top of the window.
pub const HEADER_HEIGHT: f32 = 44.0;
/// Width of the facet sidebar.
pub const SIDEBAR_WIDTH: f32 = 216.0;
pub const SIDEBAR_ROW_HEIGHT: f32 = 20.0;
pub const SIDEBAR_TOP_PADDING: f32 = 6.0;
pub const SIDEBAR_TEXT_PADDING: f32 = 8.0;
pub const GRID_PADDING: f32 = 6.0;
pub const TILE_MIN_WIDTH: f32 = 136.0;
pub const TILE_GAP: f32 = 4.0;
pub const CAPTION_HEIGHT: f32 = 26.0;
/// Width of the tag editor overlay.
pub const OVERLAY_WIDTH: f32 = 620.0;
pub const OVERLAY_HEIGHT: f32 = 380.0;
pub const EDIT_FIELD_HEIGHT: f32 = 34.0;
pub const EDIT_FIELD_STRIDE: f32 = 44.0;
pub const EDIT_FIELD_TOP: f32 = 84.0;
/// Thumbnail box aspect: width / height. Four-by-three matches camera frames.
pub const THUMB_ASPECT: f32 = 4.0 / 3.0;
/// Outer padding of the duplicate split-screen content area.
pub const DUPLICATE_PADDING: f32 = 8.0;
/// Gap between the two split-screen panels and the action bar.
pub const DUPLICATE_GAP: f32 = 8.0;
pub const DUPLICATE_FOOTER_HEIGHT: f32 = 62.0;
pub const DUPLICATE_BUTTON_HEIGHT: f32 = 36.0;
pub const DUPLICATE_PANEL_INSET: f32 = 4.0;
pub const DUPLICATE_META_HEIGHT: f32 = 72.0;
pub const LANE_SECTION_HEIGHT: f32 = 18.0;
pub const LANE_HEADER_HEIGHT: f32 = 22.0;
pub const LANE_PADDING: f32 = 5.0;
pub const LANE_GAP: f32 = 6.0;
pub const LANE_COMPARE_WIDTH: f32 = 86.0;
pub const LANE_TILE_MIN_WIDTH: f32 = 108.0;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    #[must_use]
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width: width.max(0.0),
            height: height.max(0.0),
        }
    }

    #[must_use]
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    #[must_use]
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    #[must_use]
    pub fn contains(self, point: [f32; 2]) -> bool {
        point[0] >= self.x && point[0] < self.right() && point[1] >= self.y && point[1] < self.bottom()
    }
}

/// Geometry of one frame, derived only from the viewport size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub viewport: [f32; 2],
    pub header: Rect,
    pub sidebar: Rect,
    pub grid: Rect,
    pub tile_min_width: f32,
    pub columns: usize,
    pub tile_width: f32,
    pub thumb_height: f32,
    pub tile_height: f32,
}

impl Metrics {
    #[must_use]
    pub fn compute(viewport: [f32; 2]) -> Self {
        Self::compute_with_tile_min(viewport, TILE_MIN_WIDTH)
    }

    #[must_use]
    pub fn compute_with_tile_min(viewport: [f32; 2], tile_min_width: f32) -> Self {
        let width = viewport[0].max(1.0);
        let height = viewport[1].max(1.0);
        let header = Rect::new(0.0, 0.0, width, HEADER_HEIGHT.min(height));
        let sidebar_width = SIDEBAR_WIDTH.min(width * 0.45);
        let sidebar = Rect::new(
            0.0,
            header.bottom(),
            sidebar_width,
            (height - header.bottom()).max(0.0),
        );
        let grid = Rect::new(
            sidebar.right(),
            header.bottom(),
            (width - sidebar.right()).max(0.0),
            (height - header.bottom()).max(0.0),
        );
        Self::from_layout([width, height], header, sidebar, grid, tile_min_width)
    }

    fn from_layout(viewport: [f32; 2], header: Rect, sidebar: Rect, grid: Rect, tile_min_width: f32) -> Self {
        let min_w = tile_min_width.max(48.0);
        let usable = (grid.width - GRID_PADDING * 2.0).max(min_w);
        let mut columns = ((usable + TILE_GAP) / (min_w + TILE_GAP)).floor() as usize;
        columns = columns.max(1);
        let tile_width = ((usable - TILE_GAP * (columns as f32 - 1.0)) / columns as f32).max(1.0);
        let thumb_height = tile_width / THUMB_ASPECT;
        Self {
            viewport,
            header,
            sidebar,
            grid,
            tile_min_width: min_w,
            columns,
            tile_width,
            thumb_height,
            tile_height: thumb_height + CAPTION_HEIGHT,
        }
    }

    #[must_use]
    pub fn rows(&self, count: usize) -> usize {
        count.div_ceil(self.columns)
    }

    #[must_use]
    pub fn content_height(&self, count: usize) -> f32 {
        if count == 0 {
            return 0.0;
        }
        let rows = self.rows(count) as f32;
        GRID_PADDING * 2.0 + rows * self.tile_height + (rows - 1.0).max(0.0) * TILE_GAP
    }

    #[must_use]
    pub fn max_scroll(&self, count: usize) -> f32 {
        (self.content_height(count) - self.grid.height).max(0.0)
    }

    #[must_use]
    pub fn clamp_scroll(&self, scroll: f32, count: usize) -> f32 {
        scroll.clamp(0.0, self.max_scroll(count))
    }

    fn origin(&self, index: usize, scroll: f32) -> (f32, f32) {
        let column = index % self.columns;
        let row = index / self.columns;
        (
            self.grid.x + GRID_PADDING + column as f32 * (self.tile_width + TILE_GAP),
            self.grid.y + GRID_PADDING + row as f32 * (self.tile_height + TILE_GAP) - scroll,
        )
    }

    #[must_use]
    pub fn tile_rect(&self, index: usize, scroll: f32) -> Rect {
        let (x, y) = self.origin(index, scroll);
        Rect::new(x, y, self.tile_width, self.tile_height)
    }

    #[must_use]
    pub fn thumb_rect(&self, index: usize, scroll: f32) -> Rect {
        let (x, y) = self.origin(index, scroll);
        Rect::new(x, y, self.tile_width, self.thumb_height)
    }

    #[must_use]
    pub fn caption_rect(&self, index: usize, scroll: f32) -> Rect {
        let (x, y) = self.origin(index, scroll);
        Rect::new(x, y + self.thumb_height, self.tile_width, CAPTION_HEIGHT)
    }

    /// Index under a point, if any. Points in gaps and padding hit nothing.
    #[must_use]
    pub fn tile_at(&self, point: [f32; 2], scroll: f32, count: usize) -> Option<usize> {
        if !self.grid.contains(point) || count == 0 {
            return None;
        }
        let local_x = point[0] - self.grid.x - GRID_PADDING;
        let local_y = point[1] - self.grid.y - GRID_PADDING + scroll;
        if local_x < 0.0 || local_y < 0.0 {
            return None;
        }
        let stride_x = self.tile_width + TILE_GAP;
        let stride_y = self.tile_height + TILE_GAP;
        let column = (local_x / stride_x).floor() as usize;
        let row = (local_y / stride_y).floor() as usize;
        if column >= self.columns {
            return None;
        }
        let within_x = local_x - column as f32 * stride_x;
        let within_y = local_y - row as f32 * stride_y;
        if within_x > self.tile_width || within_y > self.tile_height {
            return None;
        }
        let index = row * self.columns + column;
        (index < count).then_some(index)
    }

    /// Indices of tiles that intersect the grid viewport, in row-major order.
    #[must_use]
    pub fn visible_indices(&self, scroll: f32, count: usize) -> Vec<usize> {
        if count == 0 {
            return Vec::new();
        }
        let rows = self.rows(count);
        let stride_y = self.tile_height + TILE_GAP;
        let first_row = ((scroll - GRID_PADDING) / stride_y).floor().max(0.0) as usize;
        let last_row = (((scroll + self.grid.height - GRID_PADDING) / stride_y).floor() as usize)
            .min(rows.saturating_sub(1));
        let mut indices = Vec::new();
        for row in first_row..=last_row {
            for column in 0..self.columns {
                let index = row * self.columns + column;
                if index < count {
                    indices.push(index);
                }
            }
        }
        indices
    }

    /// Geometry of the duplicate review screen (split-screen previews plus the
    /// action bar), all inside the content area right of the sidebar.
    #[must_use]
    pub fn duplicate_layout(&self) -> DuplicateLayout {
        duplicate_layout_in(self.grid)
    }

    #[must_use]
    pub fn lanes_split(&self) -> LanesSplit {
        if self.grid.width >= 600.0 {
            let lanes_w = (self.grid.width * 0.34).clamp(260.0, 440.0);
            let lanes_rect = Rect::new(self.grid.x, self.grid.y, lanes_w, self.grid.height);
            let review_rect = Rect::new(
                lanes_rect.right() + 1.0,
                self.grid.y,
                (self.grid.width - lanes_w - 1.0).max(1.0),
                self.grid.height,
            );
            LanesSplit {
                lanes_rect,
                review_rect: Some(review_rect),
            }
        } else {
            LanesSplit {
                lanes_rect: self.grid,
                review_rect: None,
            }
        }
    }

    #[must_use]
    pub fn browse_split(&self) -> BrowseSplit {
        if self.grid.width >= 600.0 {
            let preview_w = (self.grid.width * 0.42).clamp(260.0, 660.0);
            let grid_w = (self.grid.width - preview_w - 1.0).max(1.0);
            let grid_rect = Rect::new(self.grid.x, self.grid.y, grid_w, self.grid.height);
            let preview_rect = Rect::new(grid_rect.right() + 1.0, self.grid.y, preview_w, self.grid.height);
            BrowseSplit {
                grid: Self::from_layout(
                    self.viewport,
                    self.header,
                    self.sidebar,
                    grid_rect,
                    self.tile_min_width,
                ),
                preview_rect: Some(preview_rect),
            }
        } else {
            BrowseSplit {
                grid: *self,
                preview_rect: None,
            }
        }
    }

    #[must_use]
    pub fn browse_split_with_preview(&self, show_preview: bool) -> BrowseSplit {
        if show_preview {
            self.browse_split()
        } else {
            BrowseSplit {
                grid: *self,
                preview_rect: None,
            }
        }
    }

    #[must_use]
    pub fn lanes_layout(&self, specs: &[LaneSpec]) -> LanesLayout {
        LanesLayout::compute(self, specs)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrowseSplit {
    pub grid: Metrics,
    pub preview_rect: Option<Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LanesSplit {
    pub lanes_rect: Rect,
    pub review_rect: Option<Rect>,
}

/// Scroll of the sidebar list for `rows` rows.
#[must_use]
pub fn sidebar_max_scroll(sidebar: Rect, rows: usize, row_height: f32) -> f32 {
    (SIDEBAR_TOP_PADDING + rows as f32 * row_height - sidebar.height).max(0.0)
}

#[must_use]
pub fn sidebar_row_rect(sidebar: Rect, index: usize, scroll: f32) -> Rect {
    Rect::new(
        sidebar.x,
        sidebar.y + SIDEBAR_TOP_PADDING + index as f32 * SIDEBAR_ROW_HEIGHT - scroll,
        sidebar.width,
        SIDEBAR_ROW_HEIGHT,
    )
}

#[must_use]
pub fn sidebar_row_at(sidebar: Rect, point: [f32; 2], scroll: f32, rows: usize) -> Option<usize> {
    if !sidebar.contains(point) {
        return None;
    }
    let local = point[1] - sidebar.y - SIDEBAR_TOP_PADDING + scroll;
    if local < 0.0 {
        return None;
    }
    let index = (local / SIDEBAR_ROW_HEIGHT).floor() as usize;
    (index < rows).then_some(index)
}

/// Largest rect with `image_aspect` (width / height) that fits inside `bounds`,
/// centred.
#[must_use]
pub fn fit_rect(bounds: Rect, image_aspect: f32) -> Rect {
    if image_aspect <= 0.0 || !image_aspect.is_finite() || bounds.width <= 0.0 || bounds.height <= 0.0 {
        return Rect::new(bounds.x, bounds.y, 0.0, 0.0);
    }
    let bounds_aspect = bounds.width / bounds.height.max(0.0001);
    if image_aspect > bounds_aspect {
        let width = bounds.width;
        let height = width / image_aspect;
        Rect::new(bounds.x, bounds.y + (bounds.height - height) * 0.5, width, height)
    } else {
        let height = bounds.height;
        let width = height * image_aspect;
        Rect::new(bounds.x + (bounds.width - width) * 0.5, bounds.y, width, height)
    }
}

/// Centred modal panel for the tag editor, clamped to the viewport.
#[must_use]
pub fn overlay_rect(viewport: [f32; 2]) -> Rect {
    let width = OVERLAY_WIDTH.min((viewport[0] * 0.92).max(320.0));
    let height = OVERLAY_HEIGHT.min((viewport[1] * 0.92).max(260.0));
    Rect::new(
        (viewport[0] - width).max(0.0) * 0.5,
        (viewport[1] - height).max(0.0) * 0.5,
        width,
        height,
    )
}

#[must_use]
pub fn editor_field_rect(overlay: Rect, index: usize) -> Rect {
    Rect::new(
        overlay.x + 24.0,
        overlay.y + EDIT_FIELD_TOP + index as f32 * EDIT_FIELD_STRIDE,
        (overlay.width - 48.0).max(1.0),
        EDIT_FIELD_HEIGHT,
    )
}

#[must_use]
pub fn editor_field_at(overlay: Rect, point: [f32; 2], field_count: usize) -> Option<usize> {
    (0..field_count).find(|index| editor_field_rect(overlay, *index).contains(point))
}

#[must_use]
pub fn header_settings_button(header: Rect) -> Rect {
    let x = (header.x + 172.0).min((header.right() - 84.0).max(header.x + 8.0));
    let width = 96.0f32.min((header.right() - x - 8.0).max(24.0));
    let height = 19.0f32.min((header.height - 6.0).max(12.0));
    Rect::new(x, header.y + 4.0, width, height)
}
