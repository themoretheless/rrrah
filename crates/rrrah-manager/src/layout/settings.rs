//! Modal settings dialog geometry and hit-testing.
#![allow(clippy::cast_precision_loss, clippy::similar_names, clippy::too_many_lines)]

use super::Rect;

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
