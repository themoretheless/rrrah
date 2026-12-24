//! Persistent application and dedup settings for `rrrah-manager`.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::struct_excessive_bools
)]

use std::path::Path;

use anyhow::{Context, Result};
use rrrah_catalog::SimilarSearchOptions;
use serde::{Deserialize, Serialize};

use crate::duplicates::SimilarityPreset;

pub const RADIUS_RANGE: (u32, u32) = (4, 48);
pub const PHASH_RADIUS_RANGE: (u32, u32) = (2, 16);
pub const LOCAL_MAX_DISTANCE_RANGE: (u32, u32) = (16, 64);
pub const MIN_INLIERS_RANGE: (usize, usize) = (4, 16);
pub const BURST_WINDOW_RANGE: (u64, u64) = (1, 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TileSize {
    Compact,
    #[default]
    Normal,
    Large,
}

impl TileSize {
    #[must_use]
    pub const fn min_width(self) -> f32 {
        match self {
            Self::Compact => 110.0,
            Self::Normal => crate::layout::TILE_MIN_WIDTH,
            Self::Large => 184.0,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Compact => "COMPACT",
            Self::Normal => "NORMAL",
            Self::Large => "LARGE",
        }
    }

    #[must_use]
    pub const fn step(self, delta: i32) -> Self {
        let variants = [Self::Compact, Self::Normal, Self::Large];
        let idx = match self {
            Self::Compact => 0usize,
            Self::Normal => 1usize,
            Self::Large => 2usize,
        };
        let next = if delta >= 0 {
            (idx + 1) % variants.len()
        } else {
            (idx + variants.len() - 1) % variants.len()
        };
        variants[next]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThumbFit {
    #[default]
    Cover,
    Contain,
}

impl ThumbFit {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cover => "COVER",
            Self::Contain => "FIT",
        }
    }

    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Cover => Self::Contain,
            Self::Contain => Self::Cover,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UiScale {
    Small,
    #[default]
    Normal,
    Large,
}

impl UiScale {
    #[must_use]
    pub const fn factor(self) -> f32 {
        match self {
            Self::Small => 0.88,
            Self::Normal => 1.0,
            Self::Large => 1.12,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Small => "SMALL",
            Self::Normal => "NORMAL",
            Self::Large => "LARGE",
        }
    }

    #[must_use]
    pub const fn step(self, delta: i32) -> Self {
        let variants = [Self::Small, Self::Normal, Self::Large];
        let idx = match self {
            Self::Small => 0usize,
            Self::Normal => 1usize,
            Self::Large => 2usize,
        };
        let next = if delta >= 0 {
            (idx + 1) % variants.len()
        } else {
            (idx + variants.len() - 1) % variants.len()
        };
        variants[next]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub preset: Option<SimilarityPreset>,
    pub radius: u32,
    pub phash_radius: u32,
    pub local_max_distance: u32,
    pub min_inliers: usize,
    pub burst_window_secs: u64,
    pub allow_transforms: bool,
    pub include_local: bool,
    pub include_color_scene: bool,
    pub include_bursts: bool,
    pub include_filename_pairs: bool,
    pub show_browse_preview: bool,
    pub tile_size: TileSize,
    pub thumb_fit: ThumbFit,
    pub ui_scale: UiScale,
}

impl Default for AppSettings {
    fn default() -> Self {
        let balanced = SimilarSearchOptions::balanced();
        Self {
            preset: Some(SimilarityPreset::Balanced),
            radius: balanced.radius,
            phash_radius: balanced.phash_radius,
            local_max_distance: balanced.local_max_distance,
            min_inliers: balanced.min_inliers,
            burst_window_secs: balanced.burst_window_secs,
            allow_transforms: balanced.allow_transforms,
            include_local: balanced.include_local,
            include_color_scene: balanced.include_color_scene,
            include_bursts: balanced.include_bursts,
            include_filename_pairs: balanced.include_filename_pairs,
            show_browse_preview: true,
            tile_size: TileSize::Normal,
            thumb_fit: ThumbFit::Cover,
            ui_scale: UiScale::Normal,
        }
    }
}

impl AppSettings {
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.radius = self.radius.clamp(RADIUS_RANGE.0, RADIUS_RANGE.1);
        self.phash_radius = self
            .phash_radius
            .clamp(PHASH_RADIUS_RANGE.0, PHASH_RADIUS_RANGE.1);
        self.local_max_distance = self
            .local_max_distance
            .clamp(LOCAL_MAX_DISTANCE_RANGE.0, LOCAL_MAX_DISTANCE_RANGE.1);
        self.min_inliers = self.min_inliers.clamp(MIN_INLIERS_RANGE.0, MIN_INLIERS_RANGE.1);
        self.burst_window_secs = self
            .burst_window_secs
            .clamp(BURST_WINDOW_RANGE.0, BURST_WINDOW_RANGE.1);
        self.preset = self.detect_preset();
        self
    }

    #[must_use]
    pub fn similar_options(&self) -> SimilarSearchOptions {
        SimilarSearchOptions {
            radius: self.radius,
            phash_radius: self.phash_radius,
            allow_transforms: self.allow_transforms,
            include_local: self.include_local,
            local_max_distance: self.local_max_distance,
            min_inliers: self.min_inliers,
            include_color_scene: self.include_color_scene,
            include_bursts: self.include_bursts,
            burst_window_secs: self.burst_window_secs,
            include_filename_pairs: self.include_filename_pairs,
        }
    }

    #[must_use]
    pub fn detect_preset(&self) -> Option<SimilarityPreset> {
        let current = self.similar_options();
        if current == SimilarSearchOptions::strict() {
            Some(SimilarityPreset::Strict)
        } else if current == SimilarSearchOptions::balanced() {
            Some(SimilarityPreset::Balanced)
        } else if current == SimilarSearchOptions::loose() {
            Some(SimilarityPreset::Loose)
        } else if current == SimilarSearchOptions::ultra() {
            Some(SimilarityPreset::Ultra)
        } else {
            None
        }
    }

    #[must_use]
    pub fn preset_label(&self) -> &'static str {
        self.preset
            .or_else(|| self.detect_preset())
            .map_or("CUSTOM", SimilarityPreset::label)
    }

    pub fn apply_preset_full(&mut self, preset: SimilarityPreset) {
        let opts = preset_options(preset);
        self.preset = Some(preset);
        self.radius = opts.radius;
        self.phash_radius = opts.phash_radius;
        self.local_max_distance = opts.local_max_distance;
        self.min_inliers = opts.min_inliers;
        self.burst_window_secs = opts.burst_window_secs;
        self.allow_transforms = opts.allow_transforms;
        self.include_local = opts.include_local;
        self.include_color_scene = opts.include_color_scene;
        self.include_bursts = opts.include_bursts;
        self.include_filename_pairs = opts.include_filename_pairs;
    }

    pub fn cycle_preset_sensitivity(&mut self) {
        let next = self.preset.unwrap_or(SimilarityPreset::Balanced).next();
        let opts = preset_options(next);
        self.preset = Some(next);
        self.radius = opts.radius;
        self.phash_radius = opts.phash_radius;
        self.local_max_distance = opts.local_max_distance;
        self.min_inliers = opts.min_inliers;
        self.burst_window_secs = opts.burst_window_secs;
    }

    #[must_use]
    pub fn load(path: &Path) -> Self {
        let Ok(contents) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&contents) {
            Ok(parsed) => parsed.sanitized(),
            Err(error) => {
                log::warn!("failed to parse settings {}: {error}", path.display());
                Self::default()
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create settings directory {}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self).context("serialize settings")?;
        let tmp_path = temp_settings_path(path);
        std::fs::write(&tmp_path, format!("{json}\n"))
            .with_context(|| format!("write temporary settings {}", tmp_path.display()))?;
        std::fs::rename(&tmp_path, path)
            .with_context(|| format!("replace settings file {}", path.display()))?;
        Ok(())
    }
}

fn preset_options(preset: SimilarityPreset) -> SimilarSearchOptions {
    match preset {
        SimilarityPreset::Strict => SimilarSearchOptions::strict(),
        SimilarityPreset::Balanced => SimilarSearchOptions::balanced(),
        SimilarityPreset::Loose => SimilarSearchOptions::loose(),
        SimilarityPreset::Ultra => SimilarSearchOptions::ultra(),
    }
}

fn temp_settings_path(path: &Path) -> std::path::PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings.json");
    path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingField {
    Radius,
    PhashRadius,
    LocalMaxDistance,
    MinInliers,
    BurstWindowSecs,
    AllowTransforms,
    IncludeLocal,
    IncludeColorScene,
    IncludeBursts,
    IncludeFilenamePairs,
    ShowBrowsePreview,
    TileSize,
    ThumbFit,
    UiScale,
}

impl SettingField {
    pub const ALL: [Self; 14] = [
        Self::Radius,
        Self::PhashRadius,
        Self::LocalMaxDistance,
        Self::MinInliers,
        Self::BurstWindowSecs,
        Self::AllowTransforms,
        Self::IncludeLocal,
        Self::IncludeColorScene,
        Self::IncludeBursts,
        Self::IncludeFilenamePairs,
        Self::ShowBrowsePreview,
        Self::TileSize,
        Self::ThumbFit,
        Self::UiScale,
    ];

    #[must_use]
    pub const fn is_toggle(self) -> bool {
        matches!(
            self,
            Self::AllowTransforms
                | Self::IncludeLocal
                | Self::IncludeColorScene
                | Self::IncludeBursts
                | Self::IncludeFilenamePairs
                | Self::ShowBrowsePreview
        )
    }

    #[must_use]
    pub const fn is_similar_setting(self) -> bool {
        matches!(
            self,
            Self::Radius
                | Self::PhashRadius
                | Self::LocalMaxDistance
                | Self::MinInliers
                | Self::BurstWindowSecs
                | Self::AllowTransforms
                | Self::IncludeLocal
                | Self::IncludeColorScene
                | Self::IncludeBursts
                | Self::IncludeFilenamePairs
        )
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Radius => "VISUAL RADIUS",
            Self::PhashRadius => "PHASH RADIUS",
            Self::LocalMaxDistance => "LOCAL MAX DIST",
            Self::MinInliers => "GEOM INLIERS",
            Self::BurstWindowSecs => "BURST WINDOW",
            Self::AllowTransforms => "ROTATE / FLIP",
            Self::IncludeLocal => "CROPS & GEOM",
            Self::IncludeColorScene => "COLOR & SCENE",
            Self::IncludeBursts => "BURST SERIES",
            Self::IncludeFilenamePairs => "FILENAME PAIRS",
            Self::ShowBrowsePreview => "RIGHT PREVIEW",
            Self::TileSize => "TILE SIZE",
            Self::ThumbFit => "THUMB FIT",
            Self::UiScale => "TEXT SCALE",
        }
    }

    #[must_use]
    pub fn value_label(self, settings: &AppSettings) -> String {
        match self {
            Self::Radius => settings.radius.to_string(),
            Self::PhashRadius => settings.phash_radius.to_string(),
            Self::LocalMaxDistance => settings.local_max_distance.to_string(),
            Self::MinInliers => settings.min_inliers.to_string(),
            Self::BurstWindowSecs => format!("{}S", settings.burst_window_secs),
            Self::AllowTransforms => bool_label(settings.allow_transforms),
            Self::IncludeLocal => bool_label(settings.include_local),
            Self::IncludeColorScene => bool_label(settings.include_color_scene),
            Self::IncludeBursts => bool_label(settings.include_bursts),
            Self::IncludeFilenamePairs => bool_label(settings.include_filename_pairs),
            Self::ShowBrowsePreview => bool_label(settings.show_browse_preview),
            Self::TileSize => settings.tile_size.label().to_owned(),
            Self::ThumbFit => settings.thumb_fit.label().to_owned(),
            Self::UiScale => settings.ui_scale.label().to_owned(),
        }
    }

    #[must_use]
    pub const fn is_on(self, settings: &AppSettings) -> Option<bool> {
        match self {
            Self::AllowTransforms => Some(settings.allow_transforms),
            Self::IncludeLocal => Some(settings.include_local),
            Self::IncludeColorScene => Some(settings.include_color_scene),
            Self::IncludeBursts => Some(settings.include_bursts),
            Self::IncludeFilenamePairs => Some(settings.include_filename_pairs),
            Self::ShowBrowsePreview => Some(settings.show_browse_preview),
            _ => None,
        }
    }

    pub fn adjust(self, settings: &mut AppSettings, delta: i32) -> bool {
        if delta == 0 {
            return false;
        }
        let dir = delta.signum();
        let prev = settings.clone();
        match self {
            Self::Radius => {
                let next = (settings.radius as i32 + dir * 2)
                    .clamp(RADIUS_RANGE.0 as i32, RADIUS_RANGE.1 as i32) as u32;
                settings.radius = next;
            }
            Self::PhashRadius => {
                let next = (settings.phash_radius as i32 + dir)
                    .clamp(PHASH_RADIUS_RANGE.0 as i32, PHASH_RADIUS_RANGE.1 as i32)
                    as u32;
                settings.phash_radius = next;
            }
            Self::LocalMaxDistance => {
                let next = (settings.local_max_distance as i32 + dir * 2).clamp(
                    LOCAL_MAX_DISTANCE_RANGE.0 as i32,
                    LOCAL_MAX_DISTANCE_RANGE.1 as i32,
                ) as u32;
                settings.local_max_distance = next;
            }
            Self::MinInliers => {
                let next = (settings.min_inliers as i32 + dir)
                    .clamp(MIN_INLIERS_RANGE.0 as i32, MIN_INLIERS_RANGE.1 as i32)
                    as usize;
                settings.min_inliers = next;
            }
            Self::BurstWindowSecs => {
                let step = if settings.burst_window_secs >= 10 && dir > 0
                    || settings.burst_window_secs > 10 && dir < 0
                {
                    5
                } else {
                    1
                };
                let next = (settings.burst_window_secs as i64 + i64::from(dir) * step)
                    .clamp(BURST_WINDOW_RANGE.0 as i64, BURST_WINDOW_RANGE.1 as i64)
                    as u64;
                settings.burst_window_secs = next;
            }
            Self::AllowTransforms => settings.allow_transforms = !settings.allow_transforms,
            Self::IncludeLocal => settings.include_local = !settings.include_local,
            Self::IncludeColorScene => settings.include_color_scene = !settings.include_color_scene,
            Self::IncludeBursts => settings.include_bursts = !settings.include_bursts,
            Self::IncludeFilenamePairs => {
                settings.include_filename_pairs = !settings.include_filename_pairs;
            }
            Self::ShowBrowsePreview => settings.show_browse_preview = !settings.show_browse_preview,
            Self::TileSize => settings.tile_size = settings.tile_size.step(dir),
            Self::ThumbFit => settings.thumb_fit = settings.thumb_fit.toggle(),
            Self::UiScale => settings.ui_scale = settings.ui_scale.step(dir),
        }
        settings.preset = settings.detect_preset();
        *settings != prev
    }

    pub fn toggle_or_next(self, settings: &mut AppSettings) -> bool {
        self.adjust(settings, 1)
    }
}

fn bool_label(value: bool) -> String {
    if value { "ON".to_owned() } else { "OFF".to_owned() }
}

#[derive(Debug, Clone, Default)]
pub struct SettingsModal {
    pub focus: usize,
}

impl SettingsModal {
    pub fn next_field(&mut self) {
        self.focus = (self.focus + 1) % SettingField::ALL.len();
    }

    pub fn prev_field(&mut self) {
        let len = SettingField::ALL.len();
        self.focus = (self.focus + len - 1) % len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_load_round_trip_and_sanitize_out_of_range_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("settings.json");

        let mut settings = AppSettings::default();
        settings.apply_preset_full(SimilarityPreset::Loose);
        settings.radius = 24;
        settings.include_color_scene = false;
        settings.tile_size = TileSize::Large;
        settings.thumb_fit = ThumbFit::Contain;
        settings.ui_scale = UiScale::Small;
        settings.show_browse_preview = false;
        settings.preset = settings.detect_preset();
        assert_eq!(settings.preset, None);
        settings.save(&path).unwrap();

        let loaded = AppSettings::load(&path);
        assert_eq!(loaded, settings);

        std::fs::write(
            &path,
            r#"{"radius": 999, "phash_radius": 0, "local_max_distance": 100, "min_inliers": 99, "burst_window_secs": 0}"#,
        )
        .unwrap();
        let clamped = AppSettings::load(&path);
        assert_eq!(clamped.radius, RADIUS_RANGE.1);
        assert_eq!(clamped.phash_radius, PHASH_RADIUS_RANGE.0);
        assert_eq!(clamped.local_max_distance, LOCAL_MAX_DISTANCE_RANGE.1);
        assert_eq!(clamped.min_inliers, MIN_INLIERS_RANGE.1);
        assert_eq!(clamped.burst_window_secs, BURST_WINDOW_RANGE.0);
        assert_eq!(clamped.preset, None);
    }

    #[test]
    fn cycle_preset_sensitivity_keeps_manual_lane_toggles() {
        let mut settings = AppSettings::default();
        assert_eq!(settings.detect_preset(), Some(SimilarityPreset::Balanced));
        assert!(!settings.include_color_scene);
        assert!(!settings.include_bursts);

        settings.cycle_preset_sensitivity();
        assert_eq!(settings.preset, Some(SimilarityPreset::Loose));
        assert_eq!(settings.radius, SimilarSearchOptions::loose().radius);
        assert!(!settings.include_color_scene);
        assert!(!settings.include_bursts);

        settings.apply_preset_full(SimilarityPreset::Loose);
        assert_eq!(settings.detect_preset(), Some(SimilarityPreset::Loose));
        assert!(settings.include_color_scene);
        assert!(settings.include_bursts);
    }
}
