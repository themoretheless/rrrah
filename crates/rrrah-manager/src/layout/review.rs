//! Duplicate split-screen and similarity lane geometry.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use super::{
    CAPTION_HEIGHT, DUPLICATE_BUTTON_HEIGHT, DUPLICATE_FOOTER_HEIGHT, DUPLICATE_GAP, DUPLICATE_META_HEIGHT,
    DUPLICATE_PADDING, DUPLICATE_PANEL_INSET, GRID_PADDING, LANE_COMPARE_WIDTH, LANE_GAP, LANE_HEADER_HEIGHT,
    LANE_PADDING, LANE_SECTION_HEIGHT, LANE_TILE_MIN_WIDTH, Metrics, Rect, THUMB_ASPECT, TILE_GAP,
    TILE_MIN_WIDTH,
};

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
