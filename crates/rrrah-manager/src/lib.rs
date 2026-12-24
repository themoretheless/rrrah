//! rrrah-manager: the catalog browser library and CLI.
//!
//! Two entry points share one scene builder:
//!
//! * the interactive winit window (`rrrah-manager --catalog …`), or embedded
//!   in the unified `rrrah` app via [`LibrarySession`];
//! * an offscreen render to PNG (`--screenshot out.png`), which needs no
//!   window and is what the correctness checks look at.
//!
//! Thumbnails are developed from the source files by the decode crate on a
//! worker pool; this crate never rewrites a photo.

mod app;
mod duplicates;
mod edit;
mod gpu;
mod jobs;
mod layout;
mod screenshot;
mod session;
mod settings;
mod state;
mod thumbs;
mod ui;
mod visual_dedup;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Parser;
use directories::ProjectDirs;
use rrrah_catalog::Catalog;

pub use crate::{
    app::apply_editor,
    edit::Editor,
    jobs::Wakeup,
    session::{LibraryAction, LibraryLaunchOptions, LibrarySession},
    state::Filter,
    thumbs::THUMB_EDGE,
};
use crate::{
    app::{editor_for_selected, run_window},
    duplicates::DuplicateReview,
    screenshot::screenshot,
    state::LibraryState,
};

#[derive(Debug, Parser)]
#[command(name = "rrrah-manager", about = "Browse the rrrah photo catalog")]
pub struct Cli {
    /// Lin catalog path (default: the app data directory).
    #[arg(long, value_name = "PATH")]
    pub catalog: Option<PathBuf>,
    /// Index one or more local photo folders into the catalog on startup.
    #[arg(long = "folder", value_name = "DIR")]
    pub folders: Vec<PathBuf>,
    /// Positional local folder(s) to index into the catalog on startup.
    #[arg(value_name = "FOLDER")]
    pub positional_folders: Vec<PathBuf>,
    /// Render one frame to this PNG and exit; no window is opened.
    #[arg(long, value_name = "PNG")]
    pub screenshot: Option<PathBuf>,
    /// Window width in physical pixels.
    #[arg(long, default_value_t = 1600)]
    pub width: u32,
    /// Window height in physical pixels.
    #[arg(long, default_value_t = 1000)]
    pub height: u32,
    /// Longest thumbnail edge in pixels.
    #[arg(long, default_value_t = THUMB_EDGE)]
    pub edge: u32,
    /// Initial grid scroll offset in pixels (screenshot and window).
    #[arg(long, default_value_t = 0.0)]
    pub scroll: f32,
    /// Close the window after this many presented frames; zero runs forever.
    #[arg(long, default_value_t = 0)]
    pub frames: u32,
    /// Initial filter: all, favorites, year:2023, album:Name, city:Name,
    /// country:Name, person:Name or keyword:Name.
    #[arg(long, default_value = "all")]
    pub filter: String,
    /// Open the tag editor for the selected asset (useful with --screenshot).
    #[arg(long, conflicts_with = "duplicates")]
    pub edit: bool,
    /// Open the split-screen duplicate review (useful with --screenshot).
    #[arg(long, conflicts_with = "edit")]
    pub duplicates: bool,
}

pub fn run_cli() -> Result<()> {
    env_logger::init();
    let cli = Cli::parse();
    let catalog_path = cli
        .catalog
        .clone()
        .or_else(default_catalog_path)
        .context("no catalog path: pass --catalog <PATH>")?;
    let all_folders: Vec<PathBuf> = cli
        .folders
        .iter()
        .chain(cli.positional_folders.iter())
        .cloned()
        .collect();
    if cli.screenshot.is_some() && all_folders.is_empty() && !catalog_path.exists() {
        bail!(
            "catalog does not exist: {} (pass --folder <DIR> or `rrrah --import-apple`)",
            catalog_path.display()
        );
    }
    let mut catalog =
        Catalog::open(&catalog_path).with_context(|| format!("open catalog {}", catalog_path.display()))?;
    let filter = parse_filter(&cli.filter)?;
    match cli.screenshot.clone() {
        Some(target) => {
            let mut last_root_id = None;
            for folder in &all_folders {
                let report = rrrah_catalog::folder::scan_folder_with_filter(
                    &mut catalog,
                    folder,
                    rrrah_decode::is_supported_image_path,
                )
                .with_context(|| format!("scan folder {}", folder.display()))?;
                last_root_id = Some(report.root_id);
            }
            if let Err(error) = rrrah_catalog::folder::hash_size_duplicate_candidates(&mut catalog) {
                log::warn!("startup duplicate hashing failed: {error:#}");
            }
            let mut state = LibraryState::new(&catalog)?;
            if filter != state::Filter::All {
                state.set_filter(filter, &catalog)?;
            } else if let Some(root_id) = last_root_id {
                state.set_filter(state::Filter::Root(root_id), &catalog)?;
            }
            let editor = cli.edit.then(|| editor_for_selected(&state)).flatten();
            let duplicates = cli
                .duplicates
                .then(|| DuplicateReview::load(&catalog))
                .transpose()
                .context("load duplicate groups")?;
            screenshot(&cli, state, editor, duplicates.as_ref(), &target)
        }
        None => {
            let mut state = LibraryState::new_fast(&catalog)?;
            if filter != state::Filter::All {
                state.set_filter(filter, &catalog)?;
            }
            catalog.warm_in_background();
            run_window(cli, catalog, state, all_folders, &catalog_path)
        }
    }
}

#[must_use]
pub fn default_catalog_path() -> Option<PathBuf> {
    ProjectDirs::from("org", "rrrah", "rrrah").map(|dirs| dirs.data_dir().join("catalog.lin"))
}

#[must_use]
pub fn default_settings_path() -> Option<PathBuf> {
    ProjectDirs::from("org", "rrrah", "rrrah").map(|dirs| dirs.config_dir().join("settings.json"))
}

/// Parses the `--filter` spelling used by both the window and the screenshot.
pub fn parse_filter(text: &str) -> Result<state::Filter> {
    let text = text.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("all") {
        return Ok(state::Filter::All);
    }
    if text.eq_ignore_ascii_case("favorites") {
        return Ok(state::Filter::Favorites);
    }
    let Some((kind, value)) = text.split_once(':') else {
        bail!("filter must be all, favorites or kind:value, got {text:?}");
    };
    let value = value.trim();
    if value.is_empty() {
        bail!("filter {kind:?} needs a value");
    }
    match kind.trim().to_ascii_lowercase().as_str() {
        "year" => {
            Ok(state::Filter::Year(value.parse().with_context(|| {
                format!("year filter needs a number, got {value:?}")
            })?))
        }
        "album" => Ok(state::Filter::Album(value.to_owned())),
        "city" => Ok(state::Filter::City(value.to_owned())),
        "country" => Ok(state::Filter::Country(value.to_owned())),
        "person" => Ok(state::Filter::Person(value.to_owned())),
        "keyword" => Ok(state::Filter::Keyword(value.to_owned())),
        "rating" => {
            let min: u8 = value
                .parse()
                .with_context(|| format!("rating filter needs a number 1..=5, got {value:?}"))?;
            if !(1..=5).contains(&min) {
                bail!("rating filter must be between 1 and 5, got {min}");
            }
            Ok(state::Filter::MinRating(min))
        }
        other => {
            bail!("unknown filter {other:?}; expected year, album, city, country, person, keyword or rating")
        }
    }
}
