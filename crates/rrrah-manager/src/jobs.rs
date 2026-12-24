//! Asynchronous background workers so all catalog I/O, folder scanning,
//! duplicate/similarity clustering, and OS dialogs never block the UI thread.
#![allow(clippy::needless_pass_by_value, clippy::too_many_lines)]

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{Builder, JoinHandle},
};

use crossbeam_channel::{Receiver, Sender, unbounded};
use rrrah_catalog::{
    Catalog, DuplicateGroup, SimilarGroup, SimilarSearchOptions, StoredGradientFeatures, StoredLocalFeatures,
    StoredPhashFeatures, StoredRankFeatures, StoredVisualHash, folder::FolderScanReport,
};
use winit::event_loop::EventLoopProxy;

use crate::edit::Editor;

/// Event-loop wakeup handle shared with worker threads. No-op in headless tests.
#[derive(Clone, Default)]
pub struct Wakeup(Option<Arc<dyn Fn() + Send + Sync>>);

impl std::fmt::Debug for Wakeup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Wakeup").field(&self.0.is_some()).finish()
    }
}

impl Wakeup {
    #[must_use]
    pub fn new(proxy: EventLoopProxy<()>) -> Self {
        Self::from_fn(move || {
            let _ = proxy.send_event(());
        })
    }

    #[must_use]
    pub fn from_fn(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(notify)))
    }

    #[must_use]
    pub fn none() -> Self {
        Self(None)
    }

    pub fn notify(&self) {
        if let Some(callback) = &self.0 {
            callback();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimilarTarget {
    CacheOnly,
    FilterGrid,
    OpenReview { jump_to_group: Option<usize> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateTarget {
    CacheOnly,
    FilterGrid,
    OpenReview { jump_to_group: Option<usize> },
}

#[derive(Debug)]
pub struct FolderScanOutcome {
    pub report: FolderScanReport,
    pub duplicate_groups: Vec<DuplicateGroup>,
    pub missing_visual: Vec<(i64, PathBuf)>,
}

#[derive(Debug)]
pub enum JobResult {
    DuplicatesReady {
        seq: u64,
        target: DuplicateTarget,
        groups: Result<Vec<DuplicateGroup>, String>,
        roots: HashMap<i64, PathBuf>,
    },
    SimilarReady {
        seq: u64,
        options: SimilarSearchOptions,
        is_final: bool,
        target: SimilarTarget,
        groups: Result<Vec<SimilarGroup>, String>,
        roots: HashMap<i64, PathBuf>,
    },
    FolderPicked(Result<Option<PathBuf>, String>),
    FolderScanned {
        switch_filter: bool,
        result: Result<FolderScanOutcome, String>,
    },
    MissingVisualDiscovered(Vec<(i64, PathBuf)>),
    VisualBatchFlushed {
        error: Option<String>,
    },
    EditorSaved {
        save_seq: u64,
        asset_id: i64,
        filename: String,
        result: Result<(), String>,
    },
}

#[derive(Debug)]
enum IoJob {
    ComputeDuplicates {
        seq: u64,
        hash_candidates: bool,
        target: DuplicateTarget,
    },
    ScanFolder {
        path: PathBuf,
        switch_filter: bool,
    },
    DiscoverMissingVisual,
    FlushVisualBatch {
        visual: Vec<StoredVisualHash>,
        local: Vec<StoredLocalFeatures>,
        gradients: Vec<StoredGradientFeatures>,
        phash: Vec<StoredPhashFeatures>,
        rank: Vec<StoredRankFeatures>,
        trigger_similar: Option<(SimilarSearchOptions, bool)>,
    },
    SaveEditor {
        save_seq: u64,
        editor: Editor,
    },
}

#[derive(Debug, Clone, Copy)]
struct SimilarJob {
    seq: u64,
    options: SimilarSearchOptions,
    fast_only: bool,
    target: SimilarTarget,
}

#[derive(Debug, Default)]
struct ClusterState {
    pending: Option<SimilarJob>,
    running: bool,
    shutdown: bool,
}

#[derive(Debug)]
pub struct BackgroundJobs {
    wakeup: Wakeup,
    result_tx: Sender<JobResult>,
    result_rx: Receiver<JobResult>,
    io_tx: Option<Sender<IoJob>>,
    io_worker: Option<JoinHandle<()>>,
    io_in_flight: Arc<AtomicUsize>,
    cluster_state: Arc<(Mutex<ClusterState>, Condvar)>,
    cluster_seq: Arc<AtomicU64>,
    cluster_worker: Option<JoinHandle<()>>,
    dup_seq: Arc<AtomicU64>,
    picker_active: Arc<AtomicBool>,
}

impl BackgroundJobs {
    #[must_use]
    pub fn spawn(catalog: Catalog, wakeup: Wakeup) -> Self {
        let (result_tx, result_rx) = unbounded::<JobResult>();
        let (io_tx, io_rx) = unbounded::<IoJob>();
        let io_in_flight = Arc::new(AtomicUsize::new(0));
        let cluster_state = Arc::new((Mutex::new(ClusterState::default()), Condvar::new()));
        let cluster_seq = Arc::new(AtomicU64::new(0));
        let dup_seq = Arc::new(AtomicU64::new(0));
        let picker_active = Arc::new(AtomicBool::new(false));

        let io_worker = spawn_io_worker(
            catalog.clone(),
            wakeup.clone(),
            io_rx,
            result_tx.clone(),
            Arc::clone(&io_in_flight),
            Arc::clone(&cluster_state),
            Arc::clone(&cluster_seq),
        );
        let cluster_worker = spawn_cluster_worker(
            catalog.clone(),
            wakeup.clone(),
            Arc::clone(&cluster_state),
            Arc::clone(&cluster_seq),
            result_tx.clone(),
        );

        Self {
            wakeup,
            result_tx,
            result_rx,
            io_tx: Some(io_tx),
            io_worker: Some(io_worker),
            io_in_flight,
            cluster_state,
            cluster_seq,
            cluster_worker: Some(cluster_worker),
            dup_seq,
            picker_active,
        }
    }

    pub fn latest_dup_seq(&self) -> u64 {
        self.dup_seq.load(Ordering::Relaxed)
    }

    pub fn latest_cluster_seq(&self) -> u64 {
        self.cluster_seq.load(Ordering::Relaxed)
    }

    pub fn submit_similar(&self, options: SimilarSearchOptions, target: SimilarTarget) -> u64 {
        enqueue_similar(&self.cluster_state, &self.cluster_seq, options, false, target)
    }

    pub fn submit_duplicates(&self, hash_candidates: bool, target: DuplicateTarget) -> u64 {
        let seq = self.dup_seq.fetch_add(1, Ordering::Relaxed) + 1;
        self.send_io(IoJob::ComputeDuplicates {
            seq,
            hash_candidates,
            target,
        });
        seq
    }

    pub fn scan_folder(&self, path: PathBuf, switch_filter: bool) {
        self.send_io(IoJob::ScanFolder { path, switch_filter });
    }

    pub fn discover_missing_visual(&self) {
        self.send_io(IoJob::DiscoverMissingVisual);
    }

    pub fn flush_visual_batch(
        &self,
        visual: Vec<StoredVisualHash>,
        local: Vec<StoredLocalFeatures>,
        gradients: Vec<StoredGradientFeatures>,
        phash: Vec<StoredPhashFeatures>,
        rank: Vec<StoredRankFeatures>,
        trigger_similar: Option<(SimilarSearchOptions, bool)>,
    ) {
        if visual.is_empty()
            && local.is_empty()
            && gradients.is_empty()
            && phash.is_empty()
            && rank.is_empty()
        {
            if let Some((options, fast_only)) = trigger_similar {
                let _ = enqueue_similar(
                    &self.cluster_state,
                    &self.cluster_seq,
                    options,
                    fast_only,
                    SimilarTarget::CacheOnly,
                );
            }
            return;
        }
        self.send_io(IoJob::FlushVisualBatch {
            visual,
            local,
            gradients,
            phash,
            rank,
            trigger_similar,
        });
    }

    pub fn save_editor(&self, save_seq: u64, editor: Editor) {
        self.send_io(IoJob::SaveEditor { save_seq, editor });
    }

    pub fn pick_folder(&self) -> bool {
        if self
            .picker_active
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
            .is_err()
        {
            return false;
        }
        let tx = self.result_tx.clone();
        let wakeup = self.wakeup.clone();
        let active = Arc::clone(&self.picker_active);
        let spawned = Builder::new()
            .name("rrrah-folder-picker".to_owned())
            .spawn(move || {
                let result = run_folder_picker();
                let _ = tx.send(JobResult::FolderPicked(result));
                active.store(false, Ordering::Release);
                wakeup.notify();
            });
        if spawned.is_err() {
            let _ = self.result_tx.send(JobResult::FolderPicked(Err(
                "FAILED TO SPAWN FOLDER PICKER THREAD".to_owned(),
            )));
            self.picker_active.store(false, Ordering::Release);
            self.wakeup.notify();
            return false;
        }
        true
    }

    pub fn try_recv(&self) -> Option<JobResult> {
        self.result_rx.try_recv().ok()
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        if self.io_in_flight.load(Ordering::Acquire) > 0 || self.picker_active.load(Ordering::Acquire) {
            return true;
        }
        let guard = self.cluster_state.0.lock().expect("cluster state mutex poisoned");
        guard.running || guard.pending.is_some()
    }

    fn send_io(&self, job: IoJob) {
        let Some(tx) = &self.io_tx else {
            return;
        };
        self.io_in_flight.fetch_add(1, Ordering::AcqRel);
        if tx.send(job).is_err() {
            self.io_in_flight.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for BackgroundJobs {
    fn drop(&mut self) {
        self.io_tx.take();
        self.cluster_seq.fetch_add(1, Ordering::Relaxed);
        {
            let (lock, cvar) = &*self.cluster_state;
            let mut state = lock.lock().expect("cluster state mutex poisoned");
            state.pending = None;
            state.shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.io_worker.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.cluster_worker.take() {
            let _ = handle.join();
        }
    }
}

fn similar_target_rank(target: SimilarTarget) -> u8 {
    match target {
        SimilarTarget::CacheOnly => 0,
        SimilarTarget::FilterGrid => 1,
        SimilarTarget::OpenReview { .. } => 2,
    }
}

fn enqueue_similar(
    cluster_state: &(Mutex<ClusterState>, Condvar),
    cluster_seq: &AtomicU64,
    options: SimilarSearchOptions,
    fast_only: bool,
    target: SimilarTarget,
) -> u64 {
    let (lock, cvar) = cluster_state;
    let mut state = lock.lock().expect("cluster state mutex poisoned");
    if let Some(existing) = state.pending.as_mut()
        && existing.options == options
        && similar_target_rank(existing.target) > similar_target_rank(target)
    {
        // Keep the stronger user-initiated target (e.g., OpenReview) rather than
        // cancelling it with a background CacheOnly refresh.
        existing.fast_only = existing.fast_only && fast_only;
        return existing.seq;
    }
    if target == SimilarTarget::CacheOnly
        && let Some(existing) = state.pending.as_ref()
        && similar_target_rank(existing.target)
            >= similar_target_rank(SimilarTarget::OpenReview { jump_to_group: None })
    {
        return existing.seq;
    }
    let seq = cluster_seq.fetch_add(1, Ordering::Relaxed) + 1;
    state.pending = Some(SimilarJob {
        seq,
        options,
        fast_only,
        target,
    });
    cvar.notify_one();
    seq
}

fn spawn_cluster_worker(
    catalog: Catalog,
    wakeup: Wakeup,
    cluster_state: Arc<(Mutex<ClusterState>, Condvar)>,
    cluster_seq: Arc<AtomicU64>,
    result_tx: Sender<JobResult>,
) -> JoinHandle<()> {
    Builder::new()
        .name("rrrah-dedup-cluster".to_owned())
        .spawn(move || {
            let (lock, cvar) = &*cluster_state;
            loop {
                let job = {
                    let mut state = lock.lock().expect("cluster state mutex poisoned");
                    while state.pending.is_none() && !state.shutdown {
                        state = cvar.wait(state).expect("cluster state mutex poisoned");
                    }
                    if state.shutdown {
                        return;
                    }
                    let job = state.pending.take().expect("pending checked");
                    state.running = true;
                    job
                };

                if job.options.include_local && !job.fast_only {
                    let fast_opts = SimilarSearchOptions {
                        include_local: false,
                        ..job.options
                    };
                    let fast_groups = catalog
                        .similar_groups_with_options_cancel(fast_opts, || {
                            cluster_seq.load(Ordering::Relaxed) != job.seq
                        })
                        .map_err(|error| error.to_string());
                    let roots = load_roots_map(&catalog);
                    if cluster_seq.load(Ordering::Relaxed) == job.seq {
                        let _ = result_tx.send(JobResult::SimilarReady {
                            seq: job.seq,
                            options: job.options,
                            is_final: false,
                            target: job.target,
                            groups: fast_groups,
                            roots: roots.clone(),
                        });
                        wakeup.notify();
                    }
                    if cluster_seq.load(Ordering::Relaxed) == job.seq {
                        let deep_groups = catalog
                            .similar_groups_with_options_cancel(job.options, || {
                                cluster_seq.load(Ordering::Relaxed) != job.seq
                            })
                            .map_err(|error| error.to_string());
                        if cluster_seq.load(Ordering::Relaxed) == job.seq {
                            let roots = load_roots_map(&catalog);
                            let _ = result_tx.send(JobResult::SimilarReady {
                                seq: job.seq,
                                options: job.options,
                                is_final: true,
                                target: job.target,
                                groups: deep_groups,
                                roots,
                            });
                        }
                    }
                } else {
                    let query_opts = SimilarSearchOptions {
                        include_local: false,
                        ..job.options
                    };
                    let groups = catalog
                        .similar_groups_with_options_cancel(query_opts, || {
                            cluster_seq.load(Ordering::Relaxed) != job.seq
                        })
                        .map_err(|error| error.to_string());
                    let roots = load_roots_map(&catalog);
                    if cluster_seq.load(Ordering::Relaxed) == job.seq {
                        let _ = result_tx.send(JobResult::SimilarReady {
                            seq: job.seq,
                            options: job.options,
                            is_final: true,
                            target: job.target,
                            groups,
                            roots,
                        });
                    }
                }

                {
                    let mut state = lock.lock().expect("cluster state mutex poisoned");
                    state.running = false;
                }
                wakeup.notify();
            }
        })
        .expect("spawn rrrah-dedup-cluster")
}

fn spawn_io_worker(
    mut catalog: Catalog,
    wakeup: Wakeup,
    io_rx: Receiver<IoJob>,
    result_tx: Sender<JobResult>,
    io_in_flight: Arc<AtomicUsize>,
    cluster_state: Arc<(Mutex<ClusterState>, Condvar)>,
    cluster_seq: Arc<AtomicU64>,
) -> JoinHandle<()> {
    Builder::new()
        .name("rrrah-bg-io".to_owned())
        .spawn(move || {
            for job in io_rx {
                match job {
                    IoJob::ComputeDuplicates {
                        seq,
                        hash_candidates,
                        target,
                    } => {
                        let groups = (|| {
                            if hash_candidates {
                                rrrah_catalog::folder::hash_size_duplicate_candidates(&mut catalog)?;
                            }
                            catalog.duplicate_groups()
                        })()
                        .map_err(|error| error.to_string());
                        let roots = load_roots_map(&catalog);
                        let _ = result_tx.send(JobResult::DuplicatesReady {
                            seq,
                            target,
                            groups,
                            roots,
                        });
                    }
                    IoJob::ScanFolder { path, switch_filter } => {
                        let result = (|| -> Result<FolderScanOutcome, String> {
                            let report = rrrah_catalog::folder::scan_folder_with_filter(
                                &mut catalog,
                                &path,
                                rrrah_decode::is_supported_image_path,
                            )
                            .map_err(|error| error.to_string())?;
                            let duplicate_groups =
                                catalog.duplicate_groups().map_err(|error| error.to_string())?;
                            let missing_visual = catalog
                                .assets_missing_visual_hash()
                                .map_err(|error| error.to_string())?;
                            Ok(FolderScanOutcome {
                                report,
                                duplicate_groups,
                                missing_visual,
                            })
                        })();
                        let _ = result_tx.send(JobResult::FolderScanned {
                            switch_filter,
                            result,
                        });
                    }
                    IoJob::DiscoverMissingVisual => {
                        let missing = catalog.assets_missing_visual_hash().unwrap_or_default();
                        let _ = result_tx.send(JobResult::MissingVisualDiscovered(missing));
                    }
                    IoJob::FlushVisualBatch {
                        visual,
                        local,
                        gradients,
                        phash,
                        rank,
                        trigger_similar,
                    } => {
                        let mut error = None;
                        if let Err(err) = catalog.upsert_visual_hashes(&visual) {
                            error = Some(err.to_string());
                        }
                        if let Err(err) = catalog.upsert_local_features(&local)
                            && error.is_none()
                        {
                            error = Some(err.to_string());
                        }
                        if let Err(err) = catalog.upsert_gradient_features(&gradients)
                            && error.is_none()
                        {
                            error = Some(err.to_string());
                        }
                        if let Err(err) = catalog.upsert_phash_features(&phash)
                            && error.is_none()
                        {
                            error = Some(err.to_string());
                        }
                        if let Err(err) = catalog.upsert_rank_features(&rank)
                            && error.is_none()
                        {
                            error = Some(err.to_string());
                        }
                        if let Some((options, fast_only)) = trigger_similar {
                            let _ = enqueue_similar(
                                &cluster_state,
                                &cluster_seq,
                                options,
                                fast_only,
                                SimilarTarget::CacheOnly,
                            );
                        }
                        let _ = result_tx.send(JobResult::VisualBatchFlushed { error });
                    }
                    IoJob::SaveEditor { save_seq, editor } => {
                        let asset_id = editor.asset_id;
                        let filename = editor.filename.clone();
                        let result =
                            crate::apply_editor(&mut catalog, &editor).map_err(|error| error.to_string());
                        let _ = result_tx.send(JobResult::EditorSaved {
                            save_seq,
                            asset_id,
                            filename,
                            result,
                        });
                    }
                }
                io_in_flight.fetch_sub(1, Ordering::AcqRel);
                wakeup.notify();
            }
        })
        .expect("spawn rrrah-bg-io")
}

fn load_roots_map(catalog: &Catalog) -> HashMap<i64, PathBuf> {
    catalog
        .roots()
        .unwrap_or_default()
        .into_iter()
        .map(|root| (root.id, root.path))
        .collect()
}

fn run_folder_picker() -> Result<Option<PathBuf>, String> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose folder with prompt \"Select photo folder\")",
            ])
            .output()
            .map_err(|error| error.to_string())?;
        if !out.status.success() {
            return Ok(None);
        }
        let chosen = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if chosen.is_empty() {
            Ok(None)
        } else {
            Ok(Some(PathBuf::from(chosen)))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("DRAG A FOLDER INTO THE WINDOW OR PASS --folder".to_owned())
    }
}
