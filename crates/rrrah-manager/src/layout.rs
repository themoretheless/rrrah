//! Screen-space layout for the library browser.
//!
//! Every rectangle is in physical pixels, origin at the top-left, so the
//! renderer and the hit-testing code share one geometry model. All of this is
//! pure arithmetic and is tested without a GPU or a window.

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

/// Computes the 2-up duplicate review geometry inside an arbitrary `content`
/// rectangle (used for both full-content review and inline split-screen).
#[must_use]
pub fn duplicate_layout_in(content: Rect) -> DuplicateLayout {
    let padding = DUPLICATE_PADDING;
    let inner_width = (content.width - padding * 2.0).max(1.0);
    let footer_height = DUPLICATE_FOOTER_HEIGHT.min((content.height * 0.35).max(1.0));
    let footer = Rect::new(
        content.x + padding,
        (content.bottom() - padding - footer_height).max(content.y),
        inner_width,
        footer_height,
    );
    let panes_top = content.y + padding;
    let panes_bottom = (footer.y - DUPLICATE_GAP).max(panes_top);
    let pane_height = (panes_bottom - panes_top).max(1.0);
    let pane_width = ((inner_width - DUPLICATE_GAP) * 0.5).max(1.0);
    let left_panel = Rect::new(content.x + padding, panes_top, pane_width, pane_height);
    let right_panel = Rect::new(
        left_panel.right() + DUPLICATE_GAP,
        panes_top,
        pane_width,
        pane_height,
    );
    let image_height = (pane_height - DUPLICATE_META_HEIGHT - DUPLICATE_PANEL_INSET * 2.0).max(24.0);
    let image_width = (pane_width - DUPLICATE_PANEL_INSET * 2.0).max(1.0);
    let left_image = Rect::new(
        left_panel.x + DUPLICATE_PANEL_INSET,
        left_panel.y + DUPLICATE_PANEL_INSET,
        image_width,
        image_height,
    );
    let right_image = Rect::new(
        right_panel.x + DUPLICATE_PANEL_INSET,
        right_panel.y + DUPLICATE_PANEL_INSET,
        image_width,
        image_height,
    );
    let meta_top = left_image.bottom() + 8.0;
    let meta_height = (left_panel.bottom() - DUPLICATE_PANEL_INSET - meta_top).max(1.0);
    let left_meta = Rect::new(
        left_panel.x + DUPLICATE_PANEL_INSET + 4.0,
        meta_top,
        (pane_width - (DUPLICATE_PANEL_INSET + 4.0) * 2.0).max(1.0),
        meta_height,
    );
    let right_meta = Rect::new(
        right_panel.x + DUPLICATE_PANEL_INSET + 4.0,
        meta_top,
        left_meta.width,
        meta_height,
    );
    let button_gap = 12.0;
    let button_width = ((footer.width - button_gap * 2.0) / 3.0).max(1.0);
    let button_height = DUPLICATE_BUTTON_HEIGHT.min(footer.height);
    let delete_left = Rect::new(footer.x, footer.y, button_width, button_height);
    let keep_both = Rect::new(
        delete_left.right() + button_gap,
        footer.y,
        button_width,
        button_height,
    );
    let delete_right = Rect::new(
        keep_both.right() + button_gap,
        footer.y,
        button_width,
        button_height,
    );
    let note_y = footer.y + button_height + 6.0;
    let note = Rect::new(
        footer.x,
        note_y,
        footer.width,
        (footer.bottom() - note_y).max(1.0),
    );
    DuplicateLayout {
        content,
        footer,
        left_panel,
        right_panel,
        left_image,
        right_image,
        left_meta,
        right_meta,
        delete_left,
        keep_both,
        delete_right,
        note,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneSpec {
    pub has_section: bool,
    pub len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaneRects {
    pub section: Option<Rect>,
    pub panel: Rect,
    pub header: Rect,
    pub start: usize,
    pub len: usize,
    pub columns: usize,
    pub tile_width: f32,
    pub thumb_height: f32,
    pub tile_height: f32,
}

impl LaneRects {
    #[must_use]
    pub fn screen_section(&self, grid: Rect, scroll: f32) -> Option<Rect> {
        self.section
            .map(|r| Rect::new(r.x, grid.y + r.y - scroll, r.width, r.height))
    }

    #[must_use]
    pub fn screen_panel(&self, grid: Rect, scroll: f32) -> Rect {
        Rect::new(
            self.panel.x,
            grid.y + self.panel.y - scroll,
            self.panel.width,
            self.panel.height,
        )
    }

    #[must_use]
    pub fn screen_header(&self, grid: Rect, scroll: f32) -> Rect {
        Rect::new(
            self.header.x,
            grid.y + self.header.y - scroll,
            self.header.width,
            self.header.height,
        )
    }

    #[must_use]
    pub fn screen_compare_button(&self, grid: Rect, scroll: f32) -> Rect {
        let header = self.screen_header(grid, scroll);
        let width = LANE_COMPARE_WIDTH.min((header.width - 12.0).max(20.0));
        let height = 16.0_f32.min((header.height - 4.0).max(12.0));
        Rect::new(
            header.right() - width - 4.0,
            header.y + (header.height - height) * 0.5,
            width,
            height,
        )
    }

    fn tile_origin(&self, local_index: usize, grid: Rect, scroll: f32) -> (f32, f32) {
        let col = local_index % self.columns.max(1);
        let row = local_index / self.columns.max(1);
        (
            self.panel.x + LANE_PADDING + col as f32 * (self.tile_width + TILE_GAP),
            grid.y
                + self.header.y
                + LANE_HEADER_HEIGHT
                + LANE_PADDING
                + row as f32 * (self.tile_height + TILE_GAP)
                - scroll,
        )
    }

    #[must_use]
    pub fn tile_rect(&self, local_index: usize, grid: Rect, scroll: f32) -> Rect {
        let (x, y) = self.tile_origin(local_index, grid, scroll);
        Rect::new(x, y, self.tile_width, self.tile_height)
    }

    #[must_use]
    pub fn thumb_rect(&self, local_index: usize, grid: Rect, scroll: f32) -> Rect {
        let (x, y) = self.tile_origin(local_index, grid, scroll);
        Rect::new(x, y, self.tile_width, self.thumb_height)
    }

    #[must_use]
    pub fn caption_rect(&self, local_index: usize, grid: Rect, scroll: f32) -> Rect {
        let (x, y) = self.tile_origin(local_index, grid, scroll);
        Rect::new(x, y + self.thumb_height, self.tile_width, CAPTION_HEIGHT)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LanesLayout {
    pub lanes: Vec<LaneRects>,
    pub content_height: f32,
}

impl LanesLayout {
    #[must_use]
    pub fn compute(metrics: &Metrics, specs: &[LaneSpec]) -> Self {
        Self::compute_in(metrics.lanes_split().lanes_rect, specs)
    }

    #[must_use]
    pub fn compute_in(area: Rect, specs: &[LaneSpec]) -> Self {
        if specs.is_empty() {
            return Self {
                lanes: Vec::new(),
                content_height: 0.0,
            };
        }
        let panel_x = area.x + GRID_PADDING;
        let panel_w = (area.width - GRID_PADDING * 2.0).max(1.0);
        let min_tile_w = if area.width < 520.0 {
            LANE_TILE_MIN_WIDTH
        } else {
            TILE_MIN_WIDTH
        };
        let usable = (panel_w - LANE_PADDING * 2.0).max(min_tile_w);
        let columns = (((usable + TILE_GAP) / (min_tile_w + TILE_GAP)).floor() as usize).max(1);
        let tile_width = ((usable - TILE_GAP * (columns as f32 - 1.0)) / columns as f32).max(1.0);
        let thumb_height = tile_width / THUMB_ASPECT;
        let tile_height = thumb_height + CAPTION_HEIGHT;

        let mut lanes = Vec::with_capacity(specs.len());
        let mut cursor_y = GRID_PADDING;
        let mut start = 0usize;

        for spec in specs {
            let section = if spec.has_section {
                if !lanes.is_empty() {
                    cursor_y += 6.0;
                }
                let sec = Rect::new(panel_x, cursor_y, panel_w, LANE_SECTION_HEIGHT);
                cursor_y += LANE_SECTION_HEIGHT;
                Some(sec)
            } else {
                None
            };
            let header = Rect::new(panel_x, cursor_y, panel_w, LANE_HEADER_HEIGHT);
            let rows = spec.len.max(1).div_ceil(columns);
            let body_h =
                LANE_PADDING * 2.0 + rows as f32 * tile_height + (rows as f32 - 1.0).max(0.0) * TILE_GAP;
            let panel = Rect::new(panel_x, cursor_y, panel_w, LANE_HEADER_HEIGHT + body_h);
            lanes.push(LaneRects {
                section,
                panel,
                header,
                start,
                len: spec.len,
                columns,
                tile_width,
                thumb_height,
                tile_height,
            });
            start += spec.len;
            cursor_y += panel.height + LANE_GAP;
        }
        let content_height = (cursor_y - LANE_GAP + GRID_PADDING).max(0.0);
        Self {
            lanes,
            content_height,
        }
    }

    #[must_use]
    pub fn max_scroll(&self, grid: Rect) -> f32 {
        (self.content_height - grid.height).max(0.0)
    }

    #[must_use]
    pub fn clamp_scroll(&self, scroll: f32, grid: Rect) -> f32 {
        scroll.clamp(0.0, self.max_scroll(grid))
    }

    #[must_use]
    pub fn tile_rect(&self, asset_index: usize, grid: Rect, scroll: f32) -> Option<Rect> {
        let lane = self
            .lanes
            .iter()
            .find(|l| asset_index >= l.start && asset_index < l.start + l.len)?;
        Some(lane.tile_rect(asset_index - lane.start, grid, scroll))
    }

    #[must_use]
    pub fn visible_indices(&self, grid: Rect, scroll: f32) -> Vec<usize> {
        let mut out = Vec::new();
        for lane in &self.lanes {
            let panel = lane.screen_panel(grid, scroll);
            if panel.bottom() < grid.y || panel.y > grid.bottom() {
                continue;
            }
            for local_index in 0..lane.len {
                let rect = lane.tile_rect(local_index, grid, scroll);
                if rect.bottom() >= grid.y && rect.y <= grid.bottom() {
                    out.push(lane.start + local_index);
                }
            }
        }
        out
    }

    #[must_use]
    pub fn compare_button_at(&self, point: [f32; 2], grid: Rect, scroll: f32) -> Option<usize> {
        if !grid.contains(point) {
            return None;
        }
        self.lanes
            .iter()
            .position(|lane| lane.screen_compare_button(grid, scroll).contains(point))
    }

    #[cfg(test)]
    #[must_use]
    pub fn lane_header_at(&self, point: [f32; 2], grid: Rect, scroll: f32) -> Option<usize> {
        if !grid.contains(point) {
            return None;
        }
        self.lanes.iter().position(|lane| {
            lane.screen_header(grid, scroll).contains(point)
                && !lane.screen_compare_button(grid, scroll).contains(point)
        })
    }

    #[must_use]
    pub fn lane_at(&self, point: [f32; 2], grid: Rect, scroll: f32) -> Option<usize> {
        if !grid.contains(point) {
            return None;
        }
        self.lanes.iter().position(|lane| {
            let panel = lane.screen_panel(grid, scroll);
            let top = lane
                .screen_section(grid, scroll)
                .map_or(panel.y, |section| section.y);
            point[1] >= top && point[1] < panel.bottom()
        })
    }

    #[must_use]
    pub fn tile_at(&self, point: [f32; 2], grid: Rect, scroll: f32) -> Option<usize> {
        if !grid.contains(point) {
            return None;
        }
        for lane in &self.lanes {
            let panel = lane.screen_panel(grid, scroll);
            if !panel.contains(point) {
                continue;
            }
            for local_index in 0..lane.len {
                if lane.tile_rect(local_index, grid, scroll).contains(point) {
                    return Some(lane.start + local_index);
                }
            }
            return None;
        }
        None
    }
}

/// Actions of the duplicate review action bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateAction {
    DeleteLeft,
    KeepBoth,
    DeleteRight,
}

/// Screen-space geometry of the duplicate review: two preview panels and the
/// action bar beneath them. All rectangles are physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DuplicateLayout {
    pub content: Rect,
    pub footer: Rect,
    pub left_panel: Rect,
    pub right_panel: Rect,
    pub left_image: Rect,
    pub right_image: Rect,
    pub left_meta: Rect,
    pub right_meta: Rect,
    pub delete_left: Rect,
    pub keep_both: Rect,
    pub delete_right: Rect,
    /// Status / help line under the three buttons.
    pub note: Rect,
}

impl DuplicateLayout {
    #[must_use]
    pub fn button_rect(&self, action: DuplicateAction) -> Rect {
        match action {
            DuplicateAction::DeleteLeft => self.delete_left,
            DuplicateAction::KeepBoth => self.keep_both,
            DuplicateAction::DeleteRight => self.delete_right,
        }
    }

    /// Action-button under a point, if any. Gaps, panels and padding hit
    /// nothing.
    #[must_use]
    pub fn action_at(&self, point: [f32; 2]) -> Option<DuplicateAction> {
        [
            DuplicateAction::DeleteLeft,
            DuplicateAction::KeepBoth,
            DuplicateAction::DeleteRight,
        ]
        .into_iter()
        .find(|action| self.button_rect(*action).contains(point))
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsHit {
    Close,
    Done,
    Reset,
    AddFolder,
    Preset(crate::duplicates::SimilarityPreset),
    Row(usize),
    RowDec(usize),
    RowInc(usize),
    RowToggle(usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SettingsRowRects {
    pub index: usize,
    pub row: Rect,
    pub dec: Option<Rect>,
    pub value: Rect,
    pub inc: Option<Rect>,
    pub toggle: Option<Rect>,
}

#[derive(Debug, Clone)]
pub struct SettingsLayout {
    pub panel: Rect,
    pub close_btn: Rect,
    pub presets_label: Rect,
    pub preset_btns: [(crate::duplicates::SimilarityPreset, Rect); 4],
    pub left_thresh_section: Rect,
    pub left_lanes_section: Rect,
    pub right_viewer_section: Rect,
    pub right_info_section: Rect,
    pub info_card: Rect,
    pub add_folder_btn: Rect,
    pub rows: Vec<SettingsRowRects>,
    pub reset_btn: Rect,
    pub done_btn: Rect,
}

impl SettingsLayout {
    pub const WIDTH: f32 = 740.0;
    pub const HEIGHT: f32 = 556.0;

    #[must_use]
    pub fn compute(viewport: [f32; 2]) -> Self {
        use crate::duplicates::SimilarityPreset;

        let width = Self::WIDTH.min((viewport[0] - 24.0).max(320.0));
        let height = Self::HEIGHT.min((viewport[1] - 24.0).max(320.0));
        let panel = Rect::new(
            (viewport[0] - width).max(0.0) * 0.5,
            (viewport[1] - height).max(0.0) * 0.5,
            width,
            height,
        );
        let pad = 20.0;
        let inner_w = (panel.width - pad * 2.0).max(200.0);
        let close_btn = Rect::new(panel.right() - pad - 26.0, panel.y + 12.0, 26.0, 22.0);

        let preset_y = panel.y + 52.0;
        let preset_h = 28.0;
        let presets_label = Rect::new(panel.x + pad, preset_y, 128.0, preset_h);
        let chips_x = presets_label.right() + 10.0;
        let chips_w = (panel.right() - pad - chips_x).max(120.0);
        let chip_gap = 8.0;
        let chip_w = ((chips_w - chip_gap * 3.0) / 4.0).max(24.0);
        let preset_btns = [
            (
                SimilarityPreset::Strict,
                Rect::new(chips_x, preset_y, chip_w, preset_h),
            ),
            (
                SimilarityPreset::Balanced,
                Rect::new(chips_x + (chip_w + chip_gap), preset_y, chip_w, preset_h),
            ),
            (
                SimilarityPreset::Loose,
                Rect::new(chips_x + (chip_w + chip_gap) * 2.0, preset_y, chip_w, preset_h),
            ),
            (
                SimilarityPreset::Ultra,
                Rect::new(chips_x + (chip_w + chip_gap) * 3.0, preset_y, chip_w, preset_h),
            ),
        ];

        let footer_y = panel.bottom() - 42.0;
        let reset_btn = Rect::new(panel.x + pad, footer_y, 136.0, 28.0);
        let done_btn = Rect::new(panel.right() - pad - 96.0, footer_y, 96.0, 28.0);

        let col_top = panel.y + 92.0;
        let col_bottom = (footer_y - 10.0).max(col_top + 120.0);
        let col_gap = 18.0;
        let col_w = ((inner_w - col_gap) * 0.5).max(120.0);
        let left_x = panel.x + pad;
        let right_x = left_x + col_w + col_gap;

        let section_h = 18.0;
        let sec_gap = 10.0;
        let avail_left = (col_bottom - col_top - section_h * 2.0 - sec_gap).max(100.0);
        let row_stride = (avail_left / 10.0).clamp(22.0, 34.0);
        let row_h = (row_stride - 6.0).clamp(18.0, 28.0);

        let left_thresh_section = Rect::new(left_x, col_top, col_w, section_h);
        let mut rows = Vec::with_capacity(crate::settings::SettingField::ALL.len());
        let thresh_start_y = left_thresh_section.bottom();
        for idx in 0..5 {
            let row = Rect::new(left_x, thresh_start_y + idx as f32 * row_stride, col_w, row_h);
            rows.push(Self::stepper_row(idx, row));
        }

        let left_lanes_section = Rect::new(
            left_x,
            thresh_start_y + 5.0 * row_stride + sec_gap,
            col_w,
            section_h,
        );
        let lanes_start_y = left_lanes_section.bottom();
        for offset in 0..5 {
            let idx = 5 + offset;
            let row = Rect::new(left_x, lanes_start_y + offset as f32 * row_stride, col_w, row_h);
            rows.push(Self::toggle_row(idx, row));
        }

        let right_viewer_section = Rect::new(right_x, col_top, col_w, section_h);
        let viewer_start_y = right_viewer_section.bottom();
        rows.push(Self::toggle_row(
            10,
            Rect::new(right_x, viewer_start_y, col_w, row_h),
        ));
        for offset in 1..4 {
            let idx = 10 + offset;
            let row = Rect::new(right_x, viewer_start_y + offset as f32 * row_stride, col_w, row_h);
            rows.push(Self::stepper_row(idx, row));
        }

        let right_info_section = Rect::new(
            right_x,
            viewer_start_y + 4.0 * row_stride + sec_gap,
            col_w,
            section_h,
        );
        let info_card = Rect::new(
            right_x,
            right_info_section.bottom() + 2.0,
            col_w,
            (col_bottom - (right_info_section.bottom() + 2.0)).max(64.0),
        );
        let add_folder_btn = Rect::new(
            info_card.x + 12.0,
            (info_card.bottom() - 34.0).max(info_card.y + 8.0),
            (info_card.width - 24.0).clamp(80.0, 156.0),
            24.0,
        );

        Self {
            panel,
            close_btn,
            presets_label,
            preset_btns,
            left_thresh_section,
            left_lanes_section,
            right_viewer_section,
            right_info_section,
            info_card,
            add_folder_btn,
            rows,
            reset_btn,
            done_btn,
        }
    }

    fn stepper_row(index: usize, row: Rect) -> SettingsRowRects {
        let btn_w = 24.0;
        let gap = 4.0;
        let val_w = 72.0;
        let inc = Rect::new(
            row.right() - 6.0 - btn_w,
            row.y + 2.0,
            btn_w,
            (row.height - 4.0).max(14.0),
        );
        let value = Rect::new(inc.x - gap - val_w, inc.y, val_w, inc.height);
        let dec = Rect::new(value.x - gap - btn_w, inc.y, btn_w, inc.height);
        SettingsRowRects {
            index,
            row,
            dec: Some(dec),
            value,
            inc: Some(inc),
            toggle: None,
        }
    }

    fn toggle_row(index: usize, row: Rect) -> SettingsRowRects {
        let pill_w = 66.0;
        let toggle = Rect::new(
            row.right() - 6.0 - pill_w,
            row.y + 2.0,
            pill_w,
            (row.height - 4.0).max(14.0),
        );
        SettingsRowRects {
            index,
            row,
            dec: None,
            value: toggle,
            inc: None,
            toggle: Some(toggle),
        }
    }

    #[must_use]
    pub fn hit_test(&self, point: [f32; 2]) -> Option<SettingsHit> {
        if self.close_btn.contains(point) {
            return Some(SettingsHit::Close);
        }
        if self.done_btn.contains(point) {
            return Some(SettingsHit::Done);
        }
        if self.reset_btn.contains(point) {
            return Some(SettingsHit::Reset);
        }
        if self.add_folder_btn.contains(point) {
            return Some(SettingsHit::AddFolder);
        }
        for (preset, rect) in self.preset_btns {
            if rect.contains(point) {
                return Some(SettingsHit::Preset(preset));
            }
        }
        for r in &self.rows {
            if r.dec.is_some_and(|rect| rect.contains(point)) {
                return Some(SettingsHit::RowDec(r.index));
            }
            if r.inc.is_some_and(|rect| rect.contains(point)) {
                return Some(SettingsHit::RowInc(r.index));
            }
            if r.toggle.is_some_and(|rect| rect.contains(point)) {
                return Some(SettingsHit::RowToggle(r.index));
            }
            if r.row.contains(point) {
                return Some(SettingsHit::Row(r.index));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> Metrics {
        Metrics::compute([1600.0, 1000.0])
    }

    #[test]
    fn splits_header_sidebar_and_grid() {
        let metrics = metrics();
        assert_eq!(metrics.header.height, HEADER_HEIGHT);
        assert_eq!(metrics.sidebar.x, 0.0);
        assert_eq!(metrics.sidebar.y, HEADER_HEIGHT);
        assert_eq!(metrics.grid.x, SIDEBAR_WIDTH);
        assert_eq!(metrics.grid.right(), 1600.0);
        assert_eq!(metrics.grid.bottom(), 1000.0);
    }

    #[test]
    fn columns_fit_the_grid_without_overflow() {
        for width in [800.0, 1200.0, 1600.0, 2560.0, 3840.0] {
            let metrics = Metrics::compute([width, 900.0]);
            let used = GRID_PADDING * 2.0
                + metrics.columns as f32 * metrics.tile_width
                + (metrics.columns as f32 - 1.0) * TILE_GAP;
            assert!(
                used <= metrics.grid.width + 0.5,
                "width {width}: used {used} > grid {}",
                metrics.grid.width
            );
            assert!(metrics.tile_width >= TILE_MIN_WIDTH - 0.5 || metrics.columns == 1);
        }
    }

    #[test]
    fn tile_rects_tile_the_grid() {
        let metrics = metrics();
        let first = metrics.tile_rect(0, 0.0);
        let second = metrics.tile_rect(1, 0.0);
        assert_eq!(first.x, metrics.grid.x + GRID_PADDING);
        assert_eq!(first.y, metrics.grid.y + GRID_PADDING);
        assert!((second.x - (first.x + metrics.tile_width + TILE_GAP)).abs() < 0.01);
        let next_row = metrics.tile_rect(metrics.columns, 0.0);
        assert!((next_row.y - (first.y + metrics.tile_height + TILE_GAP)).abs() < 0.01);
        assert_eq!(next_row.x, first.x);
    }

    #[test]
    fn hit_test_matches_layout() {
        let metrics = metrics();
        for index in [0, 1, metrics.columns, metrics.columns * 3 + 2] {
            let rect = metrics.tile_rect(index, 0.0);
            let centre = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
            assert_eq!(metrics.tile_at(centre, 0.0, 10_000), Some(index));
        }
        let gap_x = metrics.grid.x + GRID_PADDING + metrics.tile_width + TILE_GAP * 0.5;
        assert_eq!(
            metrics.tile_at([gap_x, metrics.grid.y + GRID_PADDING + 10.0], 0.0, 100),
            None
        );
        assert_eq!(
            metrics.tile_at([10.0, 100.0], 0.0, 100),
            None,
            "sidebar is not the grid"
        );
        assert_eq!(
            metrics.tile_at(
                [
                    metrics.grid.x + GRID_PADDING + 5.0,
                    metrics.grid.y + GRID_PADDING + 5.0
                ],
                0.0,
                0
            ),
            None,
            "empty library hits nothing"
        );
    }

    #[test]
    fn scroll_is_clamped_to_content() {
        let metrics = metrics();
        assert_eq!(metrics.max_scroll(0), 0.0);
        assert_eq!(metrics.clamp_scroll(50.0, 4), 0.0);
        let many = 1000;
        let max = metrics.max_scroll(many);
        assert!(max > 0.0);
        assert_eq!(metrics.clamp_scroll(max + 100.0, many), max);
        assert_eq!(metrics.clamp_scroll(-5.0, many), 0.0);
    }

    #[test]
    fn scrolling_moves_hit_test_with_the_tiles() {
        let metrics = metrics();
        let scrolled = metrics.tile_rect(metrics.columns, 100.0);
        let centre = [scrolled.x + 10.0, scrolled.y + 10.0];
        assert_eq!(metrics.tile_at(centre, 100.0, 100), Some(metrics.columns));
        // The same screen point belongs to the row above with no scroll.
        assert_eq!(metrics.tile_at(centre, 0.0, 100), Some(0));
    }

    #[test]
    fn visible_indices_cover_only_the_viewport() {
        let metrics = metrics();
        let visible = metrics.visible_indices(0.0, 10_000);
        assert!(visible.len() >= metrics.columns);
        assert!(!visible.contains(&10_000));
        for index in &visible {
            let rect = metrics.tile_rect(*index, 0.0);
            assert!(rect.bottom() >= metrics.grid.y);
            assert!(rect.y <= metrics.grid.bottom());
        }
    }

    #[test]
    fn sidebar_rows_are_addressable() {
        let metrics = metrics();
        let rect = sidebar_row_rect(metrics.sidebar, 3, 0.0);
        let point = [rect.x + 20.0, rect.y + rect.height * 0.5];
        assert_eq!(sidebar_row_at(metrics.sidebar, point, 0.0, 10), Some(3));
        assert_eq!(sidebar_row_at(metrics.sidebar, point, 0.0, 2), None);
        assert_eq!(sidebar_row_at(metrics.grid, point, 0.0, 10), None);
        let scrolled = sidebar_row_rect(metrics.sidebar, 3, 22.0);
        assert!((rect.y - scrolled.y - 22.0).abs() < 0.01);
    }

    #[test]
    fn fit_rect_letterboxes_by_aspect() {
        let bounds = Rect::new(0.0, 0.0, 400.0, 300.0);
        let landscape = fit_rect(bounds, 2.0);
        assert_eq!(landscape.width, 400.0);
        assert_eq!(landscape.height, 200.0);
        assert_eq!(landscape.y, 50.0);
        let portrait = fit_rect(bounds, 0.5);
        assert_eq!(portrait.height, 300.0);
        assert_eq!(portrait.width, 150.0);
        assert_eq!(portrait.x, 125.0);
        let square = fit_rect(bounds, 1.0);
        assert_eq!((square.width, square.height), (300.0, 300.0));
        assert_eq!(fit_rect(bounds, f32::NAN).width, 0.0);
    }

    #[test]
    fn overlay_is_centred_and_fits_small_viewports() {
        let large = overlay_rect([1600.0, 1000.0]);
        assert_eq!(large.width, OVERLAY_WIDTH);
        assert_eq!(large.height, OVERLAY_HEIGHT);
        assert!((large.x - (1600.0 - OVERLAY_WIDTH) * 0.5).abs() < 0.01);
        let small = overlay_rect([400.0, 300.0]);
        assert!(small.width <= 400.0 && small.height <= 300.0);
        assert!(small.x >= 0.0 && small.y >= 0.0);
    }

    #[test]
    fn editor_fields_are_stacked_and_addressable() {
        let overlay = overlay_rect([1600.0, 1000.0]);
        let first = editor_field_rect(overlay, 0);
        let second = editor_field_rect(overlay, 1);
        assert!((second.y - first.y - EDIT_FIELD_STRIDE).abs() < 0.01);
        assert_eq!(first.x, overlay.x + 24.0);
        let centre = [first.x + 10.0, first.y + 10.0];
        assert_eq!(editor_field_at(overlay, centre, 4), Some(0));
        assert_eq!(
            editor_field_at(overlay, [overlay.x + 2.0, overlay.y + 2.0], 4),
            None
        );
        assert_eq!(
            editor_field_at(overlay, [first.x + 5.0, first.y + EDIT_FIELD_STRIDE * 6.0], 4),
            None
        );
    }

    #[test]
    fn duplicate_layout_splits_the_content_into_two_panels_and_actions() {
        for viewport in [[1600.0, 1000.0], [900.0, 600.0], [2560.0, 1440.0]] {
            let metrics = Metrics::compute(viewport);
            let layout = metrics.duplicate_layout();
            assert_eq!(layout.content, metrics.grid);
            for rect in [layout.left_panel, layout.right_panel, layout.footer] {
                assert!(
                    rect.x >= layout.content.x - 0.01
                        && rect.right() <= layout.content.right() + 0.01
                        && rect.y >= layout.content.y - 0.01
                        && rect.bottom() <= layout.content.bottom() + 0.01,
                    "{viewport:?}: {rect:?} escapes {:?}",
                    layout.content
                );
            }
            assert!(layout.left_panel.right() <= layout.right_panel.x + 0.01);
            assert!(
                layout.left_image.x >= layout.left_panel.x
                    && layout.left_image.right() <= layout.left_panel.right() + 0.01
                    && layout.left_image.y >= layout.left_panel.y
                    && layout.left_image.bottom() <= layout.left_meta.y
            );
            assert!(
                layout.left_meta.bottom() <= layout.left_panel.bottom() + 0.01,
                "{viewport:?}: metadata escapes its panel"
            );
            assert!(layout.right_meta.right() <= layout.right_panel.right() + 0.01);
            assert!(layout.right_image.width > 0.0 && layout.right_image.height > 0.0);
            assert!(layout.delete_left.right() <= layout.keep_both.x + 0.01);
            assert!(layout.keep_both.right() <= layout.delete_right.x + 0.01);
            assert!(layout.delete_right.right() <= layout.footer.right() + 0.01);
            assert!(layout.note.y >= layout.delete_left.bottom());
        }
    }

    #[test]
    fn duplicate_action_buttons_are_hit_testable() {
        let metrics = Metrics::compute([1600.0, 1000.0]);
        let layout = metrics.duplicate_layout();
        for action in [
            DuplicateAction::DeleteLeft,
            DuplicateAction::KeepBoth,
            DuplicateAction::DeleteRight,
        ] {
            let rect = layout.button_rect(action);
            let centre = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
            assert_eq!(layout.action_at(centre), Some(action));
            assert_eq!(layout.action_at([rect.x + 2.0, rect.y + 2.0]), Some(action));
        }
        let left = layout.button_rect(DuplicateAction::DeleteLeft);
        let keep = layout.button_rect(DuplicateAction::KeepBoth);
        assert_eq!(
            layout.action_at([left.right() + (keep.x - left.right()) * 0.5, left.y + 10.0]),
            None,
            "gap between buttons hits nothing"
        );
        let image_centre = [
            layout.left_image.x + layout.left_image.width * 0.5,
            layout.left_image.y + layout.left_image.height * 0.5,
        ];
        assert_eq!(layout.action_at(image_centre), None);
        assert_eq!(
            layout.action_at([layout.note.x + 10.0, layout.note.y + 4.0]),
            None
        );
    }

    #[test]
    fn lanes_layout_stacks_non_overlapping_panels_and_hit_tests() {
        let metrics = metrics();
        let specs = [
            LaneSpec {
                has_section: true,
                len: 2,
            },
            LaneSpec {
                has_section: false,
                len: 3,
            },
            LaneSpec {
                has_section: true,
                len: 8,
            },
        ];
        let layout = metrics.lanes_layout(&specs);
        let lanes_rect = metrics.lanes_split().lanes_rect;
        assert_eq!(layout.lanes.len(), 3);
        assert!(layout.lanes[0].section.is_some());
        assert!(layout.lanes[1].section.is_none());
        assert!(layout.lanes[2].section.is_some());
        assert!(layout.lanes[0].columns >= 2);
        assert_eq!(
            (
                layout.lanes[0].start,
                layout.lanes[1].start,
                layout.lanes[2].start
            ),
            (0, 2, 5)
        );
        for pair in layout.lanes.windows(2) {
            let bottom0 = pair[0].panel.bottom();
            let top1 = pair[1].section.map_or(pair[1].panel.y, |s| s.y);
            assert!(bottom0 < top1, "lanes must not overlap");
        }

        let tile3 = layout.tile_rect(3, lanes_rect, 0.0).unwrap();
        let center3 = [tile3.x + tile3.width * 0.5, tile3.y + tile3.height * 0.5];
        assert_eq!(layout.tile_at(center3, lanes_rect, 0.0), Some(3));

        let compare1 = layout.lanes[1].screen_compare_button(lanes_rect, 0.0);
        assert_eq!(
            layout.compare_button_at(
                [
                    compare1.x + compare1.width * 0.5,
                    compare1.y + compare1.height * 0.5
                ],
                lanes_rect,
                0.0
            ),
            Some(1)
        );
        assert_eq!(
            layout.lane_header_at(
                [
                    layout.lanes[1].header.x + 16.0,
                    lanes_rect.y + layout.lanes[1].header.y + 10.0
                ],
                lanes_rect,
                0.0
            ),
            Some(1)
        );
        let lane0_panel = layout.lanes[0].screen_panel(lanes_rect, 0.0);
        let empty_body_pt = [lane0_panel.right() - 12.0, lane0_panel.bottom() - 12.0];
        assert_eq!(layout.tile_at(empty_body_pt, lanes_rect, 0.0), None);
        assert_eq!(layout.lane_header_at(empty_body_pt, lanes_rect, 0.0), None);
        assert_eq!(layout.lane_at(empty_body_pt, lanes_rect, 0.0), Some(0));
        let lane0_sec = layout.lanes[0]
            .screen_section(lanes_rect, 0.0)
            .expect("lane 0 section");
        assert_eq!(
            layout.lane_at(
                [lane0_sec.x + 12.0, lane0_sec.y + lane0_sec.height * 0.5],
                lanes_rect,
                0.0
            ),
            Some(0)
        );
        assert_eq!(
            layout.lane_at([lanes_rect.x + 4.0, lane0_panel.y + 10.0], lanes_rect, 0.0),
            Some(0)
        );
        assert_eq!(
            layout.lane_at([lanes_rect.x - 10.0, lane0_panel.y], lanes_rect, 0.0),
            None
        );

        let max_scroll = layout.max_scroll(lanes_rect);
        assert_eq!(layout.clamp_scroll(-10.0, lanes_rect), 0.0);
        assert_eq!(layout.clamp_scroll(max_scroll + 50.0, lanes_rect), max_scroll);
        assert!(layout.visible_indices(lanes_rect, 0.0).contains(&0));
    }

    #[test]
    fn lanes_split_leaves_non_overlapping_right_pane_for_review() {
        let metrics = Metrics::compute([1600.0, 1000.0]);
        let split = metrics.lanes_split();
        let review_rect = split.review_rect.expect("right split-screen rect");
        assert!(split.lanes_rect.right() < review_rect.x);
        assert!(review_rect.right() <= metrics.grid.right() + 0.01);

        let dup = duplicate_layout_in(review_rect);
        assert_eq!(dup.content, review_rect);
        assert!(dup.left_panel.x >= review_rect.x);
        assert!(dup.right_panel.right() <= review_rect.right() + 0.01);
        assert!(dup.delete_right.right() <= review_rect.right() + 0.01);

        let narrow = Metrics::compute([800.0, 600.0]);
        assert!(narrow.lanes_split().review_rect.is_none());
    }

    #[test]
    fn browse_split_reserves_non_overlapping_right_preview_pane() {
        let metrics = Metrics::compute([1600.0, 1000.0]);
        let browse = metrics.browse_split();
        let preview = browse.preview_rect.expect("right browse preview pane");
        assert!((browse.grid.grid.right() + 1.0 - preview.x).abs() <= 0.01);
        assert!((preview.right() - metrics.grid.right()).abs() <= 0.01);
        assert!(browse.grid.columns >= 3);
        let tile0 = browse.grid.tile_rect(0, 0.0);
        assert!(tile0.x >= browse.grid.grid.x);
        assert!(tile0.right() <= browse.grid.grid.right());

        let narrow = Metrics::compute([760.0, 600.0]);
        let narrow_browse = narrow.browse_split();
        assert!(narrow_browse.preview_rect.is_none());
        assert_eq!(narrow_browse.grid, narrow);

        let no_preview = metrics.browse_split_with_preview(false);
        assert!(no_preview.preview_rect.is_none());
        assert_eq!(no_preview.grid, metrics);
    }

    #[test]
    fn settings_layout_is_non_overlapping_and_hit_testable() {
        for viewport in [[1600.0, 1000.0], [900.0, 600.0]] {
            let layout = SettingsLayout::compute(viewport);
            assert!(layout.panel.x >= 0.0);
            assert!(layout.panel.y >= 0.0);
            assert!(layout.panel.right() <= viewport[0]);
            assert!(layout.panel.bottom() <= viewport[1]);
            assert_eq!(layout.rows.len(), crate::settings::SettingField::ALL.len());
            assert!(layout.rows[9].row.bottom() <= layout.reset_btn.y);
            assert!(layout.info_card.bottom() <= layout.reset_btn.y);
            assert!(layout.add_folder_btn.bottom() <= layout.info_card.bottom());

            assert_eq!(
                layout.hit_test([layout.close_btn.x + 4.0, layout.close_btn.y + 4.0]),
                Some(SettingsHit::Close)
            );
            assert_eq!(
                layout.hit_test([layout.done_btn.x + 8.0, layout.done_btn.y + 8.0]),
                Some(SettingsHit::Done)
            );
            assert_eq!(
                layout.hit_test([layout.reset_btn.x + 8.0, layout.reset_btn.y + 8.0]),
                Some(SettingsHit::Reset)
            );
            assert_eq!(
                layout.hit_test([layout.add_folder_btn.x + 8.0, layout.add_folder_btn.y + 8.0]),
                Some(SettingsHit::AddFolder)
            );
            for (preset, rect) in layout.preset_btns {
                assert_eq!(
                    layout.hit_test([rect.x + 6.0, rect.y + 6.0]),
                    Some(SettingsHit::Preset(preset))
                );
            }
            let r0 = &layout.rows[0];
            let dec = r0.dec.unwrap();
            let inc = r0.inc.unwrap();
            assert_eq!(
                layout.hit_test([dec.x + 4.0, dec.y + 4.0]),
                Some(SettingsHit::RowDec(0))
            );
            assert_eq!(
                layout.hit_test([inc.x + 4.0, inc.y + 4.0]),
                Some(SettingsHit::RowInc(0))
            );
            assert_eq!(
                layout.hit_test([r0.row.x + 8.0, r0.row.y + 6.0]),
                Some(SettingsHit::Row(0))
            );
            let t5 = layout.rows[5].toggle.unwrap();
            assert_eq!(
                layout.hit_test([t5.x + 8.0, t5.y + 6.0]),
                Some(SettingsHit::RowToggle(5))
            );
        }

        let metrics = Metrics::compute([900.0, 600.0]);
        let btn = header_settings_button(metrics.header);
        assert!(btn.x >= metrics.header.x + 160.0);
        assert!(btn.bottom() <= metrics.header.bottom());
    }
}
