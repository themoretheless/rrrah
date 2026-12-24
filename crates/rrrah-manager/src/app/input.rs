#![allow(clippy::too_many_lines)]
use winit::keyboard::KeyCode;

use super::{ManagerApp, Mode};
use crate::{
    duplicates::{DuplicateReview, ReviewKind, Side, SimilarityPreset},
    layout::{
        self, DuplicateAction, SettingsHit, SettingsLayout, duplicate_layout_in, editor_field_at,
        header_settings_button, overlay_rect, sidebar_max_scroll, sidebar_row_at,
    },
    settings::{AppSettings, SettingField},
    state,
};

impl ManagerApp {
    pub(crate) fn handle_click(&mut self, point: [f32; 2]) {
        if self.settings_modal.is_some() {
            self.handle_settings_click(point);
            return;
        }
        if let Mode::Edit(editor) = &mut self.mode {
            let overlay = overlay_rect(self.metrics.viewport);
            if let Some(index) = editor_field_at(overlay, point, crate::edit::EditField::ALL.len()) {
                editor.focus = index;
            }
            self.request_redraw();
            return;
        }
        if header_settings_button(self.metrics.header).contains(point) {
            self.open_settings();
            return;
        }
        if let Some(row) = sidebar_row_at(
            self.metrics.sidebar,
            point,
            self.state.sidebar_scroll,
            self.state.rows.len(),
        ) {
            if self
                .state
                .rows
                .get(row)
                .is_some_and(state::SidebarRow::is_settings)
            {
                self.open_settings();
                return;
            }
            if self
                .state
                .rows
                .get(row)
                .is_some_and(super::super::state::SidebarRow::is_add_folder)
            {
                self.pick_and_add_folder();
                self.request_redraw();
                return;
            }
            if self
                .state
                .rows
                .get(row)
                .is_some_and(super::super::state::SidebarRow::is_duplicates)
            {
                if matches!(self.mode, Mode::Browse) && self.state.filter == state::Filter::Duplicates {
                    self.enter_duplicates_at_selected();
                    return;
                }
                self.open_duplicates_lanes();
                return;
            }
            if self
                .state
                .rows
                .get(row)
                .is_some_and(super::super::state::SidebarRow::is_similar)
            {
                if matches!(self.mode, Mode::Browse) && self.state.filter == state::Filter::Similar {
                    self.enter_similar_at_selected();
                    return;
                }
                self.open_similar_lanes();
                return;
            }
            self.pending_review_dup_seq = None;
            self.pending_review_sim_seq = None;
            if matches!(self.mode, Mode::Lightbox) {
                self.mode = Mode::Browse;
            }
            if matches!(self.mode, Mode::Duplicates(_)) {
                if let Err(error) = self.state.activate_row(row, &self.catalog) {
                    log::warn!("filter failed: {error:#}");
                }
                self.exit_duplicates();
                return;
            }
            match self.state.activate_row(row, &self.catalog) {
                Ok(changed) => {
                    self.rebuild_lane_review();
                    self.refresh_busy_status();
                    if changed {
                        self.request_redraw();
                    }
                }
                Err(error) => {
                    log::warn!("filter failed: {error:#}");
                }
            }
            return;
        }
        if matches!(self.mode, Mode::Lightbox) {
            return;
        }
        if let Mode::Duplicates(_) = &self.mode {
            let layout = self.metrics.duplicate_layout();
            match layout.action_at(point) {
                Some(DuplicateAction::DeleteLeft) => {
                    self.delete_duplicate_side(Side::Left);
                }
                Some(DuplicateAction::DeleteRight) => {
                    self.delete_duplicate_side(Side::Right);
                }
                Some(DuplicateAction::KeepBoth) => self.skip_duplicate_pair(),
                None => {}
            }
            return;
        }
        if let Some(review_rect) = self.active_inline_review_rect()
            && review_rect.contains(point)
        {
            let layout = duplicate_layout_in(review_rect);
            match layout.action_at(point) {
                Some(DuplicateAction::DeleteLeft) => {
                    self.delete_duplicate_side(Side::Left);
                }
                Some(DuplicateAction::DeleteRight) => {
                    self.delete_duplicate_side(Side::Right);
                }
                Some(DuplicateAction::KeepBoth) => self.skip_duplicate_pair(),
                None => {
                    if let Some(pair) = self.lane_review.as_ref().and_then(DuplicateReview::current_pair)
                        && let Some(lane) = self
                            .state
                            .lanes
                            .iter()
                            .find(|lane| lane.group_index == pair.group_index)
                    {
                        if layout.left_panel.contains(point) {
                            self.state.selected = lane.start.min(self.state.assets.len().saturating_sub(1));
                            self.ensure_selected_visible();
                            self.request_redraw();
                        } else if layout.right_panel.contains(point) {
                            let offset = (1 + pair.pair_index).min(lane.len.saturating_sub(1));
                            self.state.selected =
                                (lane.start + offset).min(self.state.assets.len().saturating_sub(1));
                            self.ensure_selected_visible();
                            self.request_redraw();
                        }
                    }
                }
            }
            return;
        }
        if self.state.is_lane_view() {
            let lanes_rect = self.lanes_rect();
            let layout = self.metrics.lanes_layout(&self.state.lane_specs());
            if let Some(lane_index) = layout.compare_button_at(point, lanes_rect, self.state.scroll)
                && let Some(lane) = self.state.lanes.get(lane_index)
            {
                let gidx = lane.group_index;
                self.state.selected = lane.start.min(self.state.assets.len().saturating_sub(1));
                match self.state.filter {
                    state::Filter::Duplicates => self.enter_duplicates_with_jump(Some(gidx)),
                    state::Filter::Similar => self.enter_similar_with_jump(Some(gidx)),
                    _ => {}
                }
                return;
            }
            if let Some(index) = layout.tile_at(point, lanes_rect, self.state.scroll) {
                self.state.selected = index;
                if self.lane_review.is_none() {
                    self.rebuild_lane_review();
                }
                self.ensure_selected_visible();
                self.sync_lane_review_to_selection();
                self.request_redraw();
                return;
            }
            if let Some(lane_index) = layout.lane_at(point, lanes_rect, self.state.scroll)
                && let Some(lane) = self.state.lanes.get(lane_index)
            {
                let in_lane =
                    self.state.selected >= lane.start && self.state.selected < lane.start + lane.len;
                if !in_lane {
                    self.state.selected = lane.start.min(self.state.assets.len().saturating_sub(1));
                }
                if self.lane_review.is_none() {
                    self.rebuild_lane_review();
                }
                self.ensure_selected_visible();
                self.sync_lane_review_to_selection();
                self.request_redraw();
            }
            return;
        }
        if let Some(preview_rect) = self.active_browse_preview_rect()
            && preview_rect.contains(point)
        {
            return;
        }
        if let Some(index) = self.grid_tile_at(point) {
            if self.modifiers.super_key() || self.modifiers.control_key() {
                self.state.toggle_select(index);
            } else if self.modifiers.shift_key() {
                self.state.select_range(index);
            } else {
                self.state.select_single(index);
            }
            self.sync_lane_review_to_selection();
            self.request_redraw();
        }
    }

    pub(crate) fn handle_settings_click(&mut self, point: [f32; 2]) {
        let layout = SettingsLayout::compute(self.metrics.viewport);
        if !layout.panel.contains(point) {
            self.close_settings();
            return;
        }
        match layout.hit_test(point) {
            Some(SettingsHit::Close | SettingsHit::Done) => self.close_settings(),
            Some(SettingsHit::Reset) => {
                self.settings = AppSettings::default();
                self.apply_display_settings_change();
                self.apply_similar_settings_change();
            }
            Some(SettingsHit::AddFolder) => self.pick_and_add_folder(),
            Some(SettingsHit::Preset(preset)) => {
                self.settings.apply_preset_full(preset);
                self.apply_similar_settings_change();
            }
            Some(SettingsHit::Row(idx)) => {
                if let Some(modal) = &mut self.settings_modal {
                    modal.focus = idx.min(SettingField::ALL.len().saturating_sub(1));
                }
                let field = SettingField::ALL[idx];
                if field.is_toggle() && field.toggle_or_next(&mut self.settings) {
                    if field.is_similar_setting() {
                        self.apply_similar_settings_change();
                    } else {
                        self.apply_display_settings_change();
                    }
                } else {
                    self.request_redraw();
                }
            }
            Some(SettingsHit::RowDec(idx)) => {
                self.adjust_setting_row(idx, -1);
            }
            Some(SettingsHit::RowInc(idx)) => {
                self.adjust_setting_row(idx, 1);
            }
            Some(SettingsHit::RowToggle(idx)) => {
                if let Some(modal) = &mut self.settings_modal {
                    modal.focus = idx;
                }
                let field = SettingField::ALL[idx];
                if field.toggle_or_next(&mut self.settings) {
                    if field.is_similar_setting() {
                        self.apply_similar_settings_change();
                    } else {
                        self.apply_display_settings_change();
                    }
                } else {
                    self.request_redraw();
                }
            }
            None => {}
        }
    }

    pub(crate) fn adjust_setting_row(&mut self, idx: usize, delta: i32) {
        let Some(&field) = SettingField::ALL.get(idx) else {
            return;
        };
        if let Some(modal) = &mut self.settings_modal {
            modal.focus = idx;
        }
        if field.adjust(&mut self.settings, delta) {
            if field.is_similar_setting() {
                self.apply_similar_settings_change();
            } else {
                self.apply_display_settings_change();
            }
        } else {
            self.request_redraw();
        }
    }

    pub(crate) fn handle_wheel(&mut self, delta_y: f32, vertical: bool) {
        if !vertical || self.settings_modal.is_some() || matches!(self.mode, Mode::Duplicates(_)) {
            return;
        }
        if self.metrics.sidebar.contains(self.cursor) {
            let max = sidebar_max_scroll(
                self.metrics.sidebar,
                self.state.rows.len(),
                layout::SIDEBAR_ROW_HEIGHT,
            );
            self.state.sidebar_scroll_by(delta_y, max);
        } else {
            let max = self.grid_max_scroll();
            self.state.scroll_by(delta_y, max);
        }
        self.request_redraw();
    }

    pub(crate) fn handle_key(&mut self, code: KeyCode, text: Option<&str>) {
        if self.settings_modal.is_some() {
            self.handle_settings_key(code);
        } else if matches!(self.mode, Mode::Edit(_)) {
            self.handle_editor_key(code, text);
        } else if matches!(self.mode, Mode::Duplicates(_)) {
            self.handle_duplicate_key(code);
        } else if matches!(self.mode, Mode::Lightbox) {
            self.handle_lightbox_key(code);
        } else {
            self.handle_browse_key(code);
        }
    }

    pub(crate) fn handle_settings_key(&mut self, code: KeyCode) {
        let shift = self.modifiers.shift_key();
        match code {
            KeyCode::Escape | KeyCode::Comma | KeyCode::KeyG => self.close_settings(),
            KeyCode::Tab => {
                if let Some(modal) = &mut self.settings_modal {
                    if shift {
                        modal.prev_field();
                    } else {
                        modal.next_field();
                    }
                }
                self.request_redraw();
            }
            KeyCode::ArrowDown | KeyCode::KeyJ => {
                if let Some(modal) = &mut self.settings_modal {
                    modal.next_field();
                }
                self.request_redraw();
            }
            KeyCode::ArrowUp | KeyCode::KeyK => {
                if let Some(modal) = &mut self.settings_modal {
                    modal.prev_field();
                }
                self.request_redraw();
            }
            KeyCode::ArrowLeft | KeyCode::Minus => {
                if let Some(focus) = self.settings_modal.as_ref().map(|m| m.focus) {
                    self.adjust_setting_row(focus, -1);
                }
            }
            KeyCode::ArrowRight | KeyCode::Equal => {
                if let Some(focus) = self.settings_modal.as_ref().map(|m| m.focus) {
                    self.adjust_setting_row(focus, 1);
                }
            }
            KeyCode::Space | KeyCode::Enter => {
                if let Some(focus) = self.settings_modal.as_ref().map(|m| m.focus)
                    && let Some(&field) = SettingField::ALL.get(focus)
                    && field.toggle_or_next(&mut self.settings)
                {
                    if field.is_similar_setting() {
                        self.apply_similar_settings_change();
                    } else {
                        self.apply_display_settings_change();
                    }
                }
            }
            KeyCode::Digit1 => {
                self.settings.apply_preset_full(SimilarityPreset::Strict);
                self.apply_similar_settings_change();
            }
            KeyCode::Digit2 => {
                self.settings.apply_preset_full(SimilarityPreset::Balanced);
                self.apply_similar_settings_change();
            }
            KeyCode::Digit3 => {
                self.settings.apply_preset_full(SimilarityPreset::Loose);
                self.apply_similar_settings_change();
            }
            KeyCode::Digit4 => {
                self.settings.apply_preset_full(SimilarityPreset::Ultra);
                self.apply_similar_settings_change();
            }
            _ => {}
        }
    }

    pub(crate) fn handle_duplicate_key(&mut self, code: KeyCode) {
        let (finished, is_similar) = match &self.mode {
            Mode::Duplicates(review) => (
                review.is_finished(),
                matches!(review.kind(), ReviewKind::Similar { .. }),
            ),
            _ => (false, false),
        };
        match code {
            KeyCode::Escape => self.exit_duplicates(),
            KeyCode::Comma | KeyCode::KeyG => self.open_settings(),
            KeyCode::Digit1 | KeyCode::KeyL if !finished => {
                self.delete_duplicate_side(Side::Left);
            }
            KeyCode::Digit2 | KeyCode::KeyR if !finished => {
                self.delete_duplicate_side(Side::Right);
            }
            KeyCode::KeyK if !finished => self.delete_smaller_duplicate(),
            KeyCode::Space | KeyCode::KeyN if !finished => {
                self.skip_duplicate_pair();
            }
            KeyCode::KeyS if !finished && !is_similar => {
                self.skip_duplicate_pair();
            }
            KeyCode::KeyT if is_similar => {
                self.settings.cycle_preset_sensitivity();
                self.apply_similar_settings_change();
            }
            KeyCode::KeyC if is_similar => {
                self.settings.include_local = !self.settings.include_local;
                self.settings.preset = self.settings.detect_preset();
                self.apply_similar_settings_change();
            }
            KeyCode::KeyP if is_similar => {
                self.settings.include_color_scene = !self.settings.include_color_scene;
                self.settings.preset = self.settings.detect_preset();
                self.apply_similar_settings_change();
            }
            KeyCode::KeyB if is_similar => {
                self.settings.include_bursts = !self.settings.include_bursts;
                self.settings.preset = self.settings.detect_preset();
                self.apply_similar_settings_change();
            }
            KeyCode::KeyX if is_similar => {
                self.settings.include_filename_pairs = !self.settings.include_filename_pairs;
                self.settings.preset = self.settings.detect_preset();
                self.apply_similar_settings_change();
            }
            KeyCode::KeyM if is_similar => {
                self.settings.allow_transforms = !self.settings.allow_transforms;
                self.settings.preset = self.settings.detect_preset();
                self.apply_similar_settings_change();
            }
            KeyCode::KeyD if finished && !is_similar => self.restart_duplicates(),
            KeyCode::KeyD if is_similar => self.enter_duplicates(),
            KeyCode::KeyS if finished && is_similar => self.restart_duplicates(),
            _ => {}
        }
    }

    pub(crate) fn handle_editor_key(&mut self, code: KeyCode, text: Option<&str>) {
        let mut cancel = false;
        let mut save = false;
        let shift = self.modifiers.shift_key();
        let control = self.modifiers.control_key();
        if let Mode::Edit(editor) = &mut self.mode {
            match code {
                KeyCode::Escape => cancel = true,
                KeyCode::Enter => save = true,
                KeyCode::Tab => {
                    if shift {
                        editor.previous_field();
                    } else {
                        editor.next_field();
                    }
                }
                KeyCode::Backspace => editor.backspace(),
                KeyCode::KeyR if control => editor.cycle_rating(),
                KeyCode::KeyF if control => editor.toggle_favorite(),
                _ => {
                    if let Some(text) = text {
                        for character in text.chars() {
                            editor.push_char(character);
                        }
                    }
                }
            }
        }
        if cancel {
            self.mode = Mode::Browse;
        }
        if save {
            self.save_editor();
        }
        self.request_redraw();
    }

    pub(crate) fn handle_rating_or_favorite_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Digit0 => {
                self.set_selected_rating(None);
                true
            }
            KeyCode::Digit1 => {
                self.set_selected_rating(Some(1));
                true
            }
            KeyCode::Digit2 => {
                self.set_selected_rating(Some(2));
                true
            }
            KeyCode::Digit3 => {
                self.set_selected_rating(Some(3));
                true
            }
            KeyCode::Digit4 => {
                self.set_selected_rating(Some(4));
                true
            }
            KeyCode::Digit5 => {
                self.set_selected_rating(Some(5));
                true
            }
            KeyCode::KeyF => {
                self.toggle_selected_favorite();
                true
            }
            _ => false,
        }
    }

    pub(crate) fn handle_lightbox_key(&mut self, code: KeyCode) {
        if self.handle_rating_or_favorite_key(code) {
            self.request_redraw();
            return;
        }
        match code {
            KeyCode::Escape | KeyCode::Enter => {
                self.mode = Mode::Browse;
                self.request_redraw();
            }
            KeyCode::Comma | KeyCode::KeyG => self.open_settings(),
            KeyCode::KeyE => self.open_editor(),
            KeyCode::ArrowLeft => {
                self.state.move_selection(-1, 0, self.metrics.columns.max(1));
                self.ensure_selected_visible();
                self.request_redraw();
            }
            KeyCode::ArrowRight => {
                self.state.move_selection(1, 0, self.metrics.columns.max(1));
                self.ensure_selected_visible();
                self.request_redraw();
            }
            _ => {}
        }
    }

    pub(crate) fn handle_browse_key(&mut self, code: KeyCode) {
        if self.state.is_lane_view()
            && self.active_inline_review_rect().is_some()
            && self
                .lane_review
                .as_ref()
                .is_some_and(|review| !review.is_finished())
        {
            match code {
                KeyCode::Digit1 | KeyCode::KeyL => {
                    self.delete_duplicate_side(Side::Left);
                    return;
                }
                KeyCode::Digit2 | KeyCode::KeyR => {
                    self.delete_duplicate_side(Side::Right);
                    return;
                }
                KeyCode::KeyK => {
                    self.delete_smaller_duplicate();
                    return;
                }
                KeyCode::Space | KeyCode::KeyN => {
                    self.skip_duplicate_pair();
                    return;
                }
                _ => {}
            }
        }
        if self.handle_rating_or_favorite_key(code) {
            self.request_redraw();
            return;
        }
        if (self.modifiers.super_key() || self.modifiers.control_key())
            && code == KeyCode::KeyA
            && !self.state.is_lane_view()
        {
            self.state.select_all();
            let count = self.state.selected_ids.len();
            self.state.message = format!("{count} PHOTOS SELECTED");
            self.request_redraw();
            return;
        }
        if matches!(code, KeyCode::KeyA | KeyCode::KeyO) {
            self.pick_and_add_folder();
            self.request_redraw();
            return;
        }
        if code == KeyCode::Space && !self.state.is_lane_view() {
            if self.state.selected_asset().is_some() {
                self.mode = Mode::Lightbox;
                self.request_redraw();
            }
            return;
        }
        if code == KeyCode::Enter {
            if self.host_viewer
                && let Some(path) = self.state.asset_path(self.state.selected)
                && path.exists()
            {
                let mut gallery = Vec::new();
                let mut gallery_index = 0usize;
                for idx in 0..self.state.assets.len() {
                    if let Some(candidate) = self.state.asset_path(idx) {
                        if idx == self.state.selected {
                            gallery_index = gallery.len();
                        }
                        gallery.push(candidate);
                    }
                }
                if gallery.is_empty() {
                    gallery.push(path.clone());
                }
                self.pending_open_in_viewer = Some((path, gallery, gallery_index));
                return;
            }
            if self.state.selected_asset().is_some() {
                self.mode = Mode::Lightbox;
                self.request_redraw();
            }
            return;
        }
        if code == KeyCode::KeyE {
            self.open_editor();
            return;
        }
        if matches!(code, KeyCode::Comma | KeyCode::KeyG) {
            self.open_settings();
            return;
        }
        if code == KeyCode::KeyD {
            if self.state.filter == state::Filter::Duplicates {
                self.enter_duplicates_at_selected();
            } else {
                self.open_duplicates_lanes();
            }
            return;
        }
        if code == KeyCode::KeyS {
            if self.state.filter == state::Filter::Similar {
                self.enter_similar_at_selected();
            } else {
                self.open_similar_lanes();
            }
            return;
        }
        if code == KeyCode::KeyV {
            match self.state.filter {
                state::Filter::Duplicates => {
                    self.enter_duplicates_at_selected();
                    return;
                }
                state::Filter::Similar => {
                    self.enter_similar_at_selected();
                    return;
                }
                _ => {}
            }
        }
        if self.state.filter == state::Filter::Similar {
            let mut changed = false;
            match code {
                KeyCode::KeyT => {
                    self.settings.cycle_preset_sensitivity();
                    changed = true;
                }
                KeyCode::KeyC => {
                    self.settings.include_local = !self.settings.include_local;
                    self.settings.preset = self.settings.detect_preset();
                    changed = true;
                }
                KeyCode::KeyP => {
                    self.settings.include_color_scene = !self.settings.include_color_scene;
                    self.settings.preset = self.settings.detect_preset();
                    changed = true;
                }
                KeyCode::KeyB => {
                    self.settings.include_bursts = !self.settings.include_bursts;
                    self.settings.preset = self.settings.detect_preset();
                    changed = true;
                }
                KeyCode::KeyX => {
                    self.settings.include_filename_pairs = !self.settings.include_filename_pairs;
                    self.settings.preset = self.settings.detect_preset();
                    changed = true;
                }
                KeyCode::KeyM => {
                    self.settings.allow_transforms = !self.settings.allow_transforms;
                    self.settings.preset = self.settings.detect_preset();
                    changed = true;
                }
                _ => {}
            }
            if changed {
                self.apply_similar_settings_change();
                return;
            }
        }
        let columns = if self.state.is_lane_view() {
            self.metrics
                .lanes_layout(&self.state.lane_specs())
                .lanes
                .first()
                .map_or(self.metrics.columns, |l| l.columns)
        } else {
            self.browse_grid_metrics().columns
        };
        let max_scroll = self.grid_max_scroll();
        match code {
            KeyCode::ArrowLeft => {
                self.state.clear_multi_select();
                self.state.move_selection_in_lanes(-1, 0, columns);
            }
            KeyCode::ArrowRight => {
                self.state.clear_multi_select();
                self.state.move_selection_in_lanes(1, 0, columns);
            }
            KeyCode::ArrowUp => {
                self.state.clear_multi_select();
                self.state.move_selection_in_lanes(0, -1, columns);
            }
            KeyCode::ArrowDown => {
                self.state.clear_multi_select();
                self.state.move_selection_in_lanes(0, 1, columns);
            }
            KeyCode::Home => self.state.select_single(0),
            KeyCode::End => {
                self.state
                    .select_single(self.state.assets.len().saturating_sub(1));
            }
            KeyCode::PageUp => {
                self.state.scroll_by(self.metrics.grid.height, max_scroll);
            }
            KeyCode::PageDown => {
                self.state.scroll_by(-self.metrics.grid.height, max_scroll);
            }
            KeyCode::Escape => {
                if !self.state.selected_ids.is_empty() {
                    self.state.clear_multi_select();
                    self.state.message.clear();
                    self.request_redraw();
                    return;
                }
                self.pending_review_dup_seq = None;
                self.pending_review_sim_seq = None;
                if let Err(error) = self.state.set_filter(state::Filter::All, &self.catalog) {
                    log::warn!("reset filter failed: {error:#}");
                }
                self.lane_review = None;
                self.refresh_busy_status();
            }
            _ => return,
        }
        self.ensure_selected_visible();
        self.sync_lane_review_to_selection();
        self.request_redraw();
    }
}
