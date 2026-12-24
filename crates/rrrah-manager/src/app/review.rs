#![allow(clippy::assigning_clones, clippy::too_many_lines)]
use rrrah_catalog::SimilarSearchOptions;

use super::{ManagerApp, Mode};
use crate::{
    duplicates::{DuplicateReview, ReviewKind, Side},
    jobs::{DuplicateTarget, JobResult, SimilarTarget},
    settings::SettingsModal,
    state,
};

impl ManagerApp {
    pub(crate) fn sync_lane_review_to_selection(&mut self) {
        let Some(review) = &mut self.lane_review else {
            return;
        };
        if let Some(lane) = self
            .state
            .lanes
            .iter()
            .find(|lane| self.state.selected >= lane.start && self.state.selected < lane.start + lane.len)
        {
            let offset = self.state.selected - lane.start;
            let pair_index = offset.saturating_sub(1);
            review.jump_to_pair(lane.group_index, pair_index);
        }
    }

    pub(crate) fn sync_selection_to_lane_review(&mut self) {
        let Some(pair) = self.lane_review.as_ref().and_then(DuplicateReview::current_pair) else {
            return;
        };
        if let Some(lane) = self
            .state
            .lanes
            .iter()
            .find(|lane| lane.group_index == pair.group_index)
        {
            let target_offset = (1 + pair.pair_index).min(lane.len.saturating_sub(1));
            let target = lane.start + target_offset;
            if target < self.state.assets.len() {
                self.state.selected = target;
                self.ensure_selected_visible();
            }
        }
    }

    pub(crate) fn rebuild_lane_review(&mut self) {
        if !matches!(self.mode, Mode::Browse) || !self.state.is_lane_view() {
            self.lane_review = None;
            return;
        }
        self.lane_review =
            match self.state.filter {
                state::Filter::Duplicates => self.state.cached_duplicates.as_ref().map(|groups| {
                    DuplicateReview::from_exact_groups(groups.clone(), self.state.roots.clone())
                }),
                state::Filter::Similar => self
                    .state
                    .cached_similar
                    .as_ref()
                    .filter(|(opts, _)| *opts == self.state.similar_options)
                    .map(|(opts, groups)| {
                        DuplicateReview::from_similar_groups(*opts, groups.clone(), self.state.roots.clone())
                    }),
                _ => None,
            };
        self.sync_lane_review_to_selection();
    }

    pub(crate) fn open_duplicates_lanes(&mut self) {
        self.pending_review_dup_seq = None;
        self.pending_review_sim_seq = None;
        self.clear_duplicate_previews();
        self.mode = Mode::Browse;
        if !self.state.switch_to_cached_duplicates() && !self.busy_duplicates {
            self.busy_duplicates = true;
            let _ = self.jobs.submit_duplicates(true, DuplicateTarget::FilterGrid);
        }
        self.rebuild_lane_review();
        self.refresh_busy_status();
        self.request_redraw();
    }

    pub(crate) fn open_similar_lanes(&mut self) {
        self.flush_visual_hashes_async(None);
        self.pending_review_dup_seq = None;
        self.pending_review_sim_seq = None;
        self.clear_duplicate_previews();
        self.mode = Mode::Browse;
        let opts = self.similar_options();
        if self.state.switch_to_cached_similar(opts) {
            if self.busy_similar_options == Some(opts) && !self.jobs.is_busy() {
                self.busy_similar = None;
                self.busy_similar_options = None;
            }
        } else if self.busy_similar.is_none() || self.busy_similar_options != Some(opts) {
            self.busy_similar = Some("COMPUTING SIMILAR...".to_owned());
            self.busy_similar_options = Some(opts);
            let _ = self.jobs.submit_similar(opts, SimilarTarget::FilterGrid);
        }
        self.rebuild_lane_review();
        self.refresh_busy_status();
        self.request_redraw();
    }

    pub(crate) fn enter_duplicates(&mut self) {
        self.enter_duplicates_with_jump(None);
    }

    pub(crate) fn enter_duplicates_at_selected(&mut self) {
        let group_index = self
            .state
            .selected_asset()
            .and_then(|asset| self.state.asset_group_index.get(&asset.id).copied());
        self.enter_duplicates_with_jump(group_index);
    }

    pub(crate) fn enter_duplicates_with_jump(&mut self, jump_to_group: Option<usize>) {
        self.pending_review_dup_seq = None;
        self.pending_review_sim_seq = None;
        self.clear_duplicate_previews();
        if let Some(groups) = self.state.cached_duplicates.clone() {
            self.state
                .set_duplicate_groups(u64::try_from(groups.len()).unwrap_or(u64::MAX));
            let mut review = DuplicateReview::from_exact_groups(groups, self.state.roots.clone());
            if let Some(gidx) = jump_to_group {
                review.jump_to_group(gidx);
            }
            self.state.message.clear();
            self.mode = Mode::Duplicates(Box::new(review));
        } else {
            self.busy_duplicates = true;
            let seq = self
                .jobs
                .submit_duplicates(true, DuplicateTarget::OpenReview { jump_to_group });
            self.pending_review_dup_seq = Some(seq);
        }
        self.refresh_busy_status();
        self.request_redraw();
    }

    pub(crate) fn exit_duplicates(&mut self) {
        self.pending_review_dup_seq = None;
        self.pending_review_sim_seq = None;
        self.clear_duplicate_previews();
        self.mode = Mode::Browse;
        self.rebuild_lane_review();
        self.refresh_busy_status();
        self.request_redraw();
    }

    pub(crate) fn restart_duplicates(&mut self) {
        let kind = match &self.mode {
            Mode::Duplicates(review) => Some(review.kind()),
            _ => None,
        };
        self.clear_duplicate_previews();
        match kind {
            Some(ReviewKind::Similar { .. }) => self.enter_similar(),
            _ => self.enter_duplicates(),
        }
    }

    pub(crate) fn similar_options(&self) -> SimilarSearchOptions {
        self.settings.similar_options()
    }

    pub(crate) fn persist_settings(&self) {
        if let Some(path) = &self.settings_path
            && let Err(error) = self.settings.save(path)
        {
            log::warn!("save settings failed: {error:#}");
        }
    }

    pub(crate) fn open_settings(&mut self) {
        if self.settings_modal.is_none() {
            self.settings_modal = Some(SettingsModal::default());
        }
        self.settings_hover = None;
        self.request_redraw();
    }

    pub(crate) fn close_settings(&mut self) {
        self.settings_modal = None;
        self.settings_hover = None;
        self.request_redraw();
    }

    pub(crate) fn apply_display_settings_change(&mut self) {
        self.persist_settings();
        self.recompute_metrics_preserve_viewport();
        let max_scroll = self.grid_max_scroll();
        self.state.scroll = self.state.scroll.clamp(0.0, max_scroll);
        self.ensure_selected_visible();
        self.state.message = format!(
            "SETTINGS: TILES {}  FIT {}  SCALE {}  PREVIEW {}",
            self.settings.tile_size.label(),
            self.settings.thumb_fit.label(),
            self.settings.ui_scale.label(),
            if self.settings.show_browse_preview {
                "ON"
            } else {
                "OFF"
            }
        );
        self.request_redraw();
    }

    pub(crate) fn apply_similar_settings_change(&mut self) {
        self.persist_settings();
        let options = self.similar_options();
        self.state.similar_options = options;
        if self.state.filter == state::Filter::Similar {
            if self.state.switch_to_cached_similar(options) {
                if self.busy_similar_options == Some(options) && !self.jobs.is_busy() {
                    self.busy_similar = None;
                    self.busy_similar_options = None;
                }
            } else {
                self.busy_similar = Some(format!(
                    "COMPUTING SIMILAR ({}, CROPS {})...",
                    self.settings.preset_label(),
                    if options.include_local { "ON" } else { "OFF" }
                ));
                self.busy_similar_options = Some(options);
                let _ = self.jobs.submit_similar(options, SimilarTarget::FilterGrid);
            }
            self.rebuild_lane_review();
            self.refresh_busy_status();
        } else if matches!(
            &self.mode,
            Mode::Duplicates(review) if matches!(review.kind(), ReviewKind::Similar { .. })
        ) {
            self.enter_similar();
        } else if self
            .state
            .cached_similar
            .as_ref()
            .is_none_or(|(cached, _)| *cached != options)
        {
            self.busy_similar = Some(format!("COMPUTING SIMILAR ({})...", self.settings.preset_label()));
            self.busy_similar_options = Some(options);
            self.refresh_busy_status();
            let _ = self.jobs.submit_similar(options, SimilarTarget::CacheOnly);
        }
        self.state.message = format!(
            "SIMILAR: {} | CROPS {} | COLOR {} | BURST {} | NAME {} | ROT {}",
            self.settings.preset_label(),
            if options.include_local { "ON" } else { "OFF" },
            if options.include_color_scene { "ON" } else { "OFF" },
            if options.include_bursts { "ON" } else { "OFF" },
            if options.include_filename_pairs {
                "ON"
            } else {
                "OFF"
            },
            if options.allow_transforms { "ON" } else { "OFF" }
        );
        self.request_redraw();
    }

    pub(crate) fn enter_similar(&mut self) {
        self.enter_similar_with_jump(None);
    }

    pub(crate) fn enter_similar_at_selected(&mut self) {
        let group_index = self
            .state
            .selected_asset()
            .and_then(|asset| self.state.asset_group_index.get(&asset.id).copied());
        self.enter_similar_with_jump(group_index);
    }

    pub(crate) fn enter_similar_with_jump(&mut self, jump_to_group: Option<usize>) {
        self.flush_visual_hashes_async(None);
        self.pending_review_dup_seq = None;
        self.pending_review_sim_seq = None;
        self.clear_duplicate_previews();
        let options = self.similar_options();
        self.state.similar_options = options;
        if let Some(groups) = self
            .state
            .cached_similar
            .as_ref()
            .filter(|(cached_opts, _)| *cached_opts == options)
            .map(|(_, groups)| groups.clone())
        {
            self.state
                .set_similar_groups(u64::try_from(groups.len()).unwrap_or(u64::MAX));
            let mut review = DuplicateReview::from_similar_groups(options, groups, self.state.roots.clone());
            if let Some(gidx) = jump_to_group {
                review.jump_to_group(gidx);
            }
            self.state.message.clear();
            self.mode = Mode::Duplicates(Box::new(review));
        } else {
            self.busy_similar = Some(format!(
                "SCANNING SIMILAR ({}, CROPS {})...",
                self.settings.preset_label(),
                if options.include_local { "ON" } else { "OFF" }
            ));
            self.busy_similar_options = Some(options);
            let seq = self
                .jobs
                .submit_similar(options, SimilarTarget::OpenReview { jump_to_group });
            self.pending_review_sim_seq = Some(seq);
        }
        self.refresh_busy_status();
        self.request_redraw();
    }

    pub(crate) fn active_review(&self) -> Option<&DuplicateReview> {
        match &self.mode {
            Mode::Duplicates(review) => Some(review.as_ref()),
            Mode::Browse if self.state.is_lane_view() => self.lane_review.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn active_review_mut(&mut self) -> Option<&mut DuplicateReview> {
        match &mut self.mode {
            Mode::Duplicates(review) => Some(review.as_mut()),
            Mode::Browse if self.state.is_lane_view() => self.lane_review.as_mut(),
            _ => None,
        }
    }

    pub(crate) fn delete_smaller_duplicate(&mut self) {
        if !self.ensure_writable_ui() {
            return;
        }
        let target_id = self.active_review().and_then(|review| {
            let side = review.smaller_side()?;
            let pair = review.current_pair()?;
            Some(match side {
                Side::Left => pair.left.id,
                Side::Right => pair.right.id,
            })
        });
        let trash = self.trash.as_ref();
        let changed = match &mut self.mode {
            Mode::Duplicates(review) => review.delete_smaller(&mut self.catalog, trash),
            Mode::Browse if self.state.is_lane_view() => self
                .lane_review
                .as_mut()
                .is_some_and(|review| review.delete_smaller(&mut self.catalog, trash)),
            _ => false,
        };
        if changed {
            self.sync_after_duplicate_delete(target_id);
        }
        self.request_redraw();
    }

    pub(crate) fn delete_duplicate_side(&mut self, side: Side) {
        if !self.ensure_writable_ui() {
            return;
        }
        let target_id = self
            .active_review()
            .and_then(DuplicateReview::current_pair)
            .map(|pair| match side {
                Side::Left => pair.left.id,
                Side::Right => pair.right.id,
            });
        let trash = self.trash.as_ref();
        let changed = match &mut self.mode {
            Mode::Duplicates(review) => review.delete_side(side, &mut self.catalog, trash),
            Mode::Browse if self.state.is_lane_view() => self
                .lane_review
                .as_mut()
                .is_some_and(|review| review.delete_side(side, &mut self.catalog, trash)),
            _ => false,
        };
        if changed {
            self.sync_after_duplicate_delete(target_id);
        }
        self.request_redraw();
    }

    pub(crate) fn sync_after_duplicate_delete(&mut self, deleted_id: Option<i64>) {
        if let Some(asset_id) = deleted_id {
            self.state.prune_deleted_asset(asset_id);
        }
        if let Some(review) = self.active_review() {
            match review.kind() {
                ReviewKind::Exact => {
                    self.state.set_duplicate_groups(review.group_count() as u64);
                }
                ReviewKind::Similar { .. } => {
                    self.state.set_similar_groups(review.group_count() as u64);
                }
            }
        }
        if let Err(error) = self.state.reload_cached_only(&self.catalog) {
            log::warn!("catalog reload after duplicate deletion failed: {error:#}");
        }
        if matches!(self.mode, Mode::Browse) && self.state.is_lane_view() {
            if let Some(review) = &mut self.lane_review
                && review.is_finished()
                && review.group_count() > 0
            {
                review.jump_to_group(review.group_count() - 1);
            }
            self.sync_selection_to_lane_review();
        }
        let _ = self.jobs.submit_duplicates(false, DuplicateTarget::CacheOnly);
        let _ = self
            .jobs
            .submit_similar(self.similar_options(), SimilarTarget::CacheOnly);
    }

    pub(crate) fn flush_visual_hashes_async(
        &mut self,
        trigger_similar: Option<(SimilarSearchOptions, bool)>,
    ) {
        if self.catalog.is_read_only() {
            self.pending_visual_hashes.clear();
            self.pending_local_features.clear();
            self.pending_gradient_features.clear();
            self.pending_phash_features.clear();
            self.pending_rank_features.clear();
            return;
        }
        let visual = std::mem::take(&mut self.pending_visual_hashes);
        let local = std::mem::take(&mut self.pending_local_features);
        let gradients = std::mem::take(&mut self.pending_gradient_features);
        let phash = std::mem::take(&mut self.pending_phash_features);
        let rank = std::mem::take(&mut self.pending_rank_features);
        let batch_count = visual
            .len()
            .max(local.len())
            .max(gradients.len())
            .max(phash.len())
            .max(rank.len());
        self.visual_since_refresh += batch_count;
        self.jobs
            .flush_visual_batch(visual, local, gradients, phash, rank, trigger_similar);
    }

    pub(crate) fn flush_visual_hashes_sync_on_exit(&mut self) {
        if self.catalog.is_read_only() {
            self.pending_visual_hashes.clear();
            self.pending_local_features.clear();
            self.pending_gradient_features.clear();
            self.pending_phash_features.clear();
            self.pending_rank_features.clear();
            return;
        }
        if !self.pending_visual_hashes.is_empty() {
            let batch = std::mem::take(&mut self.pending_visual_hashes);
            if let Err(error) = self.catalog.upsert_visual_hashes(&batch) {
                log::warn!("exit visual hash flush failed: {error:#}");
            }
        }
        if !self.pending_local_features.is_empty() {
            let batch = std::mem::take(&mut self.pending_local_features);
            if let Err(error) = self.catalog.upsert_local_features(&batch) {
                log::warn!("exit local feature flush failed: {error:#}");
            }
        }
        if !self.pending_gradient_features.is_empty() {
            let batch = std::mem::take(&mut self.pending_gradient_features);
            if let Err(error) = self.catalog.upsert_gradient_features(&batch) {
                log::warn!("exit gradient feature flush failed: {error:#}");
            }
        }
        if !self.pending_phash_features.is_empty() {
            let batch = std::mem::take(&mut self.pending_phash_features);
            if let Err(error) = self.catalog.upsert_phash_features(&batch) {
                log::warn!("exit phash feature flush failed: {error:#}");
            }
        }
        if !self.pending_rank_features.is_empty() {
            let batch = std::mem::take(&mut self.pending_rank_features);
            if let Err(error) = self.catalog.upsert_rank_features(&batch) {
                log::warn!("exit rank feature flush failed: {error:#}");
            }
        }
    }

    pub(crate) fn drain_visual_hashes(&mut self) -> bool {
        let mut drained = false;
        let prev_progress = self.state.visual_progress;
        for _ in 0..256 {
            let Some(outcome) = self.visual_dedup.try_recv() else {
                break;
            };
            drained = true;
            if let Some(features) = outcome {
                self.pending_visual_hashes.push(features.visual);
                self.pending_local_features.push(features.local);
                self.pending_gradient_features.push(features.gradients);
                self.pending_phash_features.push(features.phash);
                self.pending_rank_features.push(features.rank);
            }
        }
        let pending_count = self
            .pending_visual_hashes
            .len()
            .max(self.pending_local_features.len())
            .max(self.pending_gradient_features.len())
            .max(self.pending_phash_features.len())
            .max(self.pending_rank_features.len());
        let finished_work =
            !self.visual_dedup.is_busy() && (self.visual_since_refresh > 0 || pending_count > 0);
        let mut trigger_similar = None;
        if self.visual_since_refresh + pending_count >= 256 || finished_work {
            let opts = self.similar_options();
            let fast_only = !finished_work;
            self.busy_similar = Some(if fast_only {
                "INDEXING SIMILAR...".to_owned()
            } else {
                "COMPUTING SIMILAR...".to_owned()
            });
            self.busy_similar_options = Some(opts);
            self.refresh_busy_status();
            trigger_similar = Some((opts, fast_only));
        }
        if pending_count >= 64
            || (!self.visual_dedup.is_busy() && pending_count > 0)
            || trigger_similar.is_some()
        {
            self.flush_visual_hashes_async(trigger_similar);
        }
        if trigger_similar.is_some() {
            self.visual_since_refresh = 0;
        }
        let next_progress = if self.visual_dedup.is_busy() {
            Some(self.visual_dedup.progress())
        } else {
            None
        };
        let progress_changed = next_progress != prev_progress;
        if progress_changed {
            self.state.set_visual_progress(next_progress);
        }
        drained || progress_changed
    }

    pub(crate) fn drain_background_jobs(&mut self) -> bool {
        let mut changed = false;
        while let Some(result) = self.jobs.try_recv() {
            self.apply_job_result(result);
            changed = true;
        }
        changed
    }

    pub(crate) fn apply_job_result(&mut self, result: JobResult) {
        match result {
            JobResult::DuplicatesReady {
                seq,
                target,
                groups,
                roots,
            } => {
                if seq < self.jobs.latest_dup_seq() {
                    return;
                }
                let is_pending = self.pending_review_dup_seq == Some(seq);
                if is_pending {
                    self.pending_review_dup_seq = None;
                }
                self.busy_duplicates = false;
                match groups {
                    Ok(groups) => {
                        self.state.apply_duplicate_groups(groups.clone());
                        if let DuplicateTarget::OpenReview { jump_to_group } = target
                            && is_pending
                        {
                            self.clear_duplicate_previews();
                            let mut review = DuplicateReview::from_exact_groups(groups, roots);
                            if let Some(gidx) = jump_to_group {
                                review.jump_to_group(gidx);
                            }
                            self.state.message.clear();
                            self.mode = Mode::Duplicates(Box::new(review));
                        } else if matches!(self.mode, Mode::Browse)
                            && self.state.filter == state::Filter::Duplicates
                            && self
                                .lane_review
                                .as_ref()
                                .is_none_or(|r| r.group_count() != self.state.lanes.len())
                        {
                            self.rebuild_lane_review();
                        }
                    }
                    Err(error) => {
                        log::warn!("duplicate scan failed: {error}");
                        if is_pending || matches!(target, DuplicateTarget::FilterGrid) {
                            self.state.message = format!("DUPLICATE SCAN FAILED: {error}");
                        }
                    }
                }
                self.refresh_busy_status();
            }
            JobResult::SimilarReady {
                seq,
                options,
                is_final,
                target,
                groups,
                roots,
            } => {
                if seq < self.jobs.latest_cluster_seq() {
                    return;
                }
                let is_pending = self.pending_review_sim_seq == Some(seq);
                if is_final {
                    if is_pending {
                        self.pending_review_sim_seq = None;
                    }
                    if self.busy_similar_options == Some(options) {
                        self.busy_similar = None;
                        self.busy_similar_options = None;
                    }
                } else if self.busy_similar_options == Some(options) {
                    self.busy_similar = Some("REFINING CROPS & GRADIENTS...".to_owned());
                }
                match groups {
                    Ok(groups) => {
                        if options == self.similar_options() {
                            self.state.apply_similar_groups(options, groups.clone());
                        }
                        if let SimilarTarget::OpenReview { jump_to_group } = target
                            && is_pending
                            && (is_final || !groups.is_empty())
                        {
                            self.pending_review_sim_seq = None;
                            self.clear_duplicate_previews();
                            let mut review = DuplicateReview::from_similar_groups(options, groups, roots);
                            if let Some(gidx) = jump_to_group {
                                review.jump_to_group(gidx);
                            }
                            self.state.message.clear();
                            self.mode = Mode::Duplicates(Box::new(review));
                        } else if matches!(self.mode, Mode::Browse)
                            && self.state.filter == state::Filter::Similar
                            && self.state.similar_options == options
                            && (self
                                .lane_review
                                .as_ref()
                                .is_none_or(|r| r.group_count() != self.state.lanes.len())
                                || !matches!(target, SimilarTarget::CacheOnly))
                        {
                            self.rebuild_lane_review();
                        }
                    }
                    Err(error) => {
                        log::warn!("similar scan failed: {error}");
                        if is_pending || matches!(target, SimilarTarget::FilterGrid) {
                            self.state.message = format!("SIMILAR SCAN FAILED: {error}");
                        }
                    }
                }
                self.refresh_busy_status();
            }
            JobResult::FolderPicked(result) => match result {
                Ok(Some(path)) => self.add_folder_from_path(path),
                Ok(None) => self.state.message = "FOLDER SELECTION CANCELLED".to_owned(),
                Err(error) => self.state.message = format!("FOLDER PICKER FAILED: {error}"),
            },
            JobResult::FolderScanned {
                switch_filter,
                result,
            } => {
                self.busy_folder = None;
                match result {
                    Ok(outcome) => {
                        self.busy_duplicates = false;
                        self.state.apply_duplicate_groups(outcome.duplicate_groups);
                        if !outcome.missing_visual.is_empty() {
                            self.visual_dedup.enqueue(outcome.missing_visual);
                            self.state.set_visual_progress(Some(self.visual_dedup.progress()));
                        }
                        if switch_filter && matches!(self.mode, Mode::Browse) {
                            let filter = state::Filter::Root(outcome.report.root_id);
                            let reload_res = if self.state.filter == filter {
                                self.state.reload_cached_only(&self.catalog)
                            } else {
                                self.lane_review = None;
                                self.state.set_filter(filter, &self.catalog)
                            };
                            if let Err(error) = reload_res {
                                self.state.message = format!("RELOAD FAILED: {error}");
                                self.refresh_busy_status();
                                return;
                            }
                        } else if let Err(error) = self.state.reload_cached_only(&self.catalog) {
                            log::warn!("catalog reload after folder scan failed: {error:#}");
                        }
                        self.thumb_failed.clear();
                        if matches!(self.mode, Mode::Browse) && self.state.is_lane_view() {
                            self.rebuild_lane_review();
                        }
                        let name = outcome
                            .report
                            .root
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| outcome.report.root.to_string_lossy().into_owned());
                        self.state.message = format!(
                            "FOLDER {name}: +{} NEW, {} EXISTING",
                            outcome.report.added, outcome.report.existing
                        );
                        let opts = self.similar_options();
                        self.busy_similar = Some("COMPUTING SIMILAR...".to_owned());
                        self.busy_similar_options = Some(opts);
                        let _ = self.jobs.submit_similar(opts, SimilarTarget::CacheOnly);
                    }
                    Err(error) => {
                        self.state.message = format!("FOLDER SCAN FAILED: {error}");
                    }
                }
                self.refresh_busy_status();
            }
            JobResult::MissingVisualDiscovered(missing) => {
                if !missing.is_empty() {
                    self.visual_dedup.enqueue(missing);
                    self.state.set_visual_progress(Some(self.visual_dedup.progress()));
                }
            }
            JobResult::VisualBatchFlushed { error } => {
                if let Some(error) = error {
                    log::warn!("visual batch upsert failed: {error}");
                }
            }
            JobResult::EditorSaved {
                save_seq,
                asset_id,
                filename,
                result,
            } => {
                let matches_current_save = self.saving_editor == Some((save_seq, asset_id));
                if matches_current_save {
                    self.editor_saving = false;
                    self.saving_editor = None;
                }
                match result {
                    Ok(()) => {
                        if let Err(error) = self.state.reload_cached_only(&self.catalog) {
                            log::warn!("catalog reload after edit failed: {error:#}");
                        }
                        self.state.message = format!(
                            "SAVED TAGS FOR {}",
                            self.state
                                .selected_asset()
                                .filter(|asset| asset.id == asset_id)
                                .and_then(|asset| asset.original_filename.clone())
                                .unwrap_or(filename)
                        );
                        if matches_current_save
                            && matches!(&self.mode, Mode::Edit(editor) if editor.asset_id == asset_id)
                        {
                            self.mode = Mode::Browse;
                        }
                        let _ = self.jobs.submit_duplicates(false, DuplicateTarget::CacheOnly);
                    }
                    Err(error) => {
                        let msg = format!("SAVE FAILED: {error}");
                        if matches_current_save
                            && let Mode::Edit(editor) = &mut self.mode
                            && editor.asset_id == asset_id
                        {
                            editor.error = Some(msg);
                        } else {
                            self.state.message = msg;
                        }
                    }
                }
                self.refresh_busy_status();
            }
        }
    }

    pub(crate) fn skip_duplicate_pair(&mut self) {
        let was_browse = matches!(self.mode, Mode::Browse);
        if let Some(review) = self.active_review_mut() {
            review.skip();
            if was_browse && review.is_finished() && review.group_count() > 0 {
                review.jump_to_group(0);
            }
        }
        if was_browse && self.state.is_lane_view() {
            self.sync_selection_to_lane_review();
        }
        self.request_redraw();
    }
}
