use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use pinara_core::{
    CubeMxFileRole, CubeMxRegenerationBatch, DEFAULT_CUBEMX_DEBOUNCE_MS, DEFAULT_IGNORED_DIRS,
    DiskFileMetadata, DiskFingerprint, FilePathKey, PinaraError, WorkspaceEpoch,
    classify_cubemx_path_for_project_roots, strip_windows_verbatim_prefix,
};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::document_io::read_disk_metadata;
use crate::process::CancelToken;

/// Tuning parameters for filesystem watching, event coalescing, and self-write suppression.
#[derive(Debug, Clone, Copy)]
pub struct WatchConfig {
    pub debounce: Duration,
    pub cubemx_debounce: Duration,
    pub self_write_ttl: Duration,
    pub event_channel_capacity: usize,
    pub max_affected_dirs_per_batch: usize,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(120),
            cubemx_debounce: Duration::from_millis(DEFAULT_CUBEMX_DEBOUNCE_MS),
            self_write_ttl: Duration::from_secs(2),
            event_channel_capacity: 128,
            max_affected_dirs_per_batch: 32,
        }
    }
}

/// Verified, coalesced filesystem events emitted by `FileWatchService` toward the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// An open document's on-disk bytes diverged from its last loaded/saved fingerprint.
    DocumentExternallyModified {
        path: PathBuf,
        path_key: FilePathKey,
        disk_fingerprint: DiskFingerprint,
        disk_metadata: DiskFileMetadata,
    },
    /// An open document no longer exists at its watched path (deleted or renamed away).
    DocumentExternallyRemoved {
        path: PathBuf,
        path_key: FilePathKey,
    },
    /// Coalesced tree changes and source edits under the active workspace directory.
    WorkspaceChanged {
        epoch: WorkspaceEpoch,
        affected_dirs: Vec<PathBuf>,
        /// Observation time precedes debounce so a late delivery does not invalidate a later build.
        source_changes: HashMap<PathBuf, u64>,
    },
    /// Coalesced STM32CubeMX `.ioc` / generated-tree burst settled after `cubemx_debounce`
    /// (and deferred while a build is marked active via `set_build_in_progress(true)`).
    CubeMxRegenerated {
        epoch: WorkspaceEpoch,
        batch: CubeMxRegenerationBatch,
    },
    /// Non-fatal watch setup or backend warning.
    WatcherWarning { message: String },
}

enum WatchCommand {
    SetWorkspace {
        epoch: WorkspaceEpoch,
        root: Option<PathBuf>,
    },
    SetExtraWorkspaceRoots {
        epoch: WorkspaceEpoch,
        roots: Vec<PathBuf>,
    },
    WatchDocument {
        path: PathBuf,
        fingerprint: DiskFingerprint,
    },
    UnwatchDocument {
        path: PathBuf,
    },
    UpdateDocumentFingerprint {
        path: PathBuf,
        fingerprint: DiskFingerprint,
    },
    BeginSelfWrite {
        path: PathBuf,
    },
    FinishSelfWrite {
        path: PathBuf,
        saved_fingerprint: Option<DiskFingerprint>,
    },
    SetBuildInProgress {
        active: bool,
    },
    SetCubeMxProjectRoots {
        epoch: WorkspaceEpoch,
        roots: Vec<PathBuf>,
    },
    SetActiveBuildDir {
        build_dir: Option<PathBuf>,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
struct WatchedDocState {
    path: PathBuf,
    parent_dir: Option<PathBuf>,
    last_known_fp: DiskFingerprint,
    last_reported_fp: Option<DiskFingerprint>,
    reported_removed: bool,
}

#[derive(Debug, Default)]
struct SelfWriteRecord {
    in_flight: usize,
    recent_fingerprints: Vec<(DiskFingerprint, Instant)>,
}

/// Background filesystem watch service built on locked `notify 9.0.0`.
///
/// Design invariants:
/// - Runs exclusively on the `tokio` background runtime (zero blocking I/O on UI threads).
/// - Watches parent directories of open documents (`NonRecursive`) so atomic temp-file renames
///   and delete+recreate cycles on Windows continue emitting notifications reliably.
/// - Combines explicit `begin_self_write`/`finish_self_write` guards with SHA-256 fingerprint
///   verification so Pinara's own saves never trigger a "save -> watch -> reload" loop.
/// - Releases all OS watcher handles cleanly on `shutdown()` or `Drop`.
#[derive(Clone)]
pub struct FileWatchService {
    cmd_tx: mpsc::UnboundedSender<WatchCommand>,
    cancel: CancelToken,
    input_version: Arc<AtomicU64>,
}

impl FileWatchService {
    pub fn start(
        runtime: &Handle,
        config: WatchConfig,
    ) -> Result<(Self, mpsc::Receiver<WatchEvent>), PinaraError> {
        Self::start_with_input_version(runtime, config, Arc::new(AtomicU64::new(1)))
    }

    pub fn start_with_input_version(
        runtime: &Handle,
        config: WatchConfig,
        input_version: Arc<AtomicU64>,
    ) -> Result<(Self, mpsc::Receiver<WatchEvent>), PinaraError> {
        let (raw_tx, raw_rx) = mpsc::unbounded_channel::<notify::Result<Event>>();
        let watcher = RecommendedWatcher::new(
            move |res| {
                let _ = raw_tx.send(res);
            },
            Config::default(),
        )
        .map_err(|err| PinaraError::FileWatch {
            message: pinara_core::tr!("engine.io.watch_init_failed", err = err),
        })?;

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<WatchCommand>();
        let (event_tx, event_rx) =
            mpsc::channel::<WatchEvent>(config.event_channel_capacity.max(16));
        let cancel = CancelToken::new();

        let worker_cancel = cancel.clone();
        let worker_version = input_version.clone();
        runtime.spawn(run_watch_loop(
            watcher,
            config,
            cmd_rx,
            raw_rx,
            event_tx,
            worker_cancel,
            worker_version,
        ));

        Ok((
            Self {
                cmd_tx,
                cancel,
                input_version,
            },
            event_rx,
        ))
    }

    pub fn input_version(&self) -> u64 {
        self.input_version.load(Ordering::SeqCst)
    }

    pub fn input_version_handle(&self) -> Arc<AtomicU64> {
        self.input_version.clone()
    }

    pub fn bump_input_version(&self) -> u64 {
        self.input_version.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn set_workspace(&self, epoch: WorkspaceEpoch, root: Option<PathBuf>) {
        let _ = self.cmd_tx.send(WatchCommand::SetWorkspace { epoch, root });
    }

    pub fn set_extra_workspace_roots(&self, epoch: WorkspaceEpoch, roots: Vec<PathBuf>) {
        let _ = self
            .cmd_tx
            .send(WatchCommand::SetExtraWorkspaceRoots { epoch, roots });
    }

    pub fn watch_document(&self, path: PathBuf, fingerprint: DiskFingerprint) {
        let _ = self
            .cmd_tx
            .send(WatchCommand::WatchDocument { path, fingerprint });
    }

    pub fn unwatch_document(&self, path: PathBuf) {
        let _ = self.cmd_tx.send(WatchCommand::UnwatchDocument { path });
    }

    pub fn update_document_fingerprint(&self, path: PathBuf, fingerprint: DiskFingerprint) {
        let _ = self
            .cmd_tx
            .send(WatchCommand::UpdateDocumentFingerprint { path, fingerprint });
    }

    /// Marks the start of an in-app atomic write to `path` so transient events during
    /// `MoveFileExW` replacement are ignored.
    pub fn begin_self_write(&self, path: PathBuf) {
        let _ = self.cmd_tx.send(WatchCommand::BeginSelfWrite { path });
    }

    /// Marks the completion of an in-app atomic write to `path`, recording `saved_fingerprint`
    /// (when save succeeded) for short-TTL fingerprint suppression.
    pub fn finish_self_write(&self, path: PathBuf, saved_fingerprint: Option<DiskFingerprint>) {
        let _ = self.cmd_tx.send(WatchCommand::FinishSelfWrite {
            path,
            saved_fingerprint,
        });
    }

    /// Notifies the watch coordinator whether a configure/build pipeline is currently running.
    /// While `active` is `true`, coalesced `WatchEvent::CubeMxRegenerated` batches are held and
    /// flushed automatically once `set_build_in_progress(false)` is called.
    pub fn set_build_in_progress(&self, active: bool) {
        let _ = self
            .cmd_tx
            .send(WatchCommand::SetBuildInProgress { active });
    }

    /// Synchronizes UI-discovered `.ioc` project roots (workspace root and/or 1st-level project
    /// subdirectories) with the filesystem watcher so generated sources and build descriptors are
    /// classified relative to their `.ioc` project root even when `.ioc` itself is not rewritten.
    pub fn set_cubemx_project_roots(&self, epoch: WorkspaceEpoch, roots: Vec<PathBuf>) {
        let _ = self
            .cmd_tx
            .send(WatchCommand::SetCubeMxProjectRoots { epoch, roots });
    }

    /// Updates the currently active build output directory so build artifacts emitted by the
    /// compiler/linker never advance the workspace source input version.
    pub fn set_active_build_dir(&self, build_dir: Option<PathBuf>) {
        let _ = self
            .cmd_tx
            .send(WatchCommand::SetActiveBuildDir { build_dir });
    }

    pub fn shutdown(&self) {
        self.cancel.cancel();
        let _ = self.cmd_tx.send(WatchCommand::Shutdown);
    }
}

struct WatchCoordinator {
    watcher: RecommendedWatcher,
    config: WatchConfig,
    workspace: Option<(WorkspaceEpoch, PathBuf, FilePathKey)>,
    extra_workspace_roots: Vec<(PathBuf, FilePathKey)>,
    cubemx_project_roots: Vec<PathBuf>,
    active_build_dir: Option<FilePathKey>,
    build_in_progress: bool,
    input_version: Arc<AtomicU64>,
    watched_docs: HashMap<FilePathKey, WatchedDocState>,
    parent_dir_refs: HashMap<FilePathKey, (PathBuf, usize)>,
    self_writes: HashMap<FilePathKey, SelfWriteRecord>,
    pending_doc_checks: HashSet<FilePathKey>,
    pending_workspace_dirs: HashSet<PathBuf>,
    pending_source_changes: HashMap<PathBuf, u64>,
    pending_cubemx_events: Vec<(PathBuf, CubeMxFileRole, u64)>,
    pending_immediate_version_checks: Vec<PathBuf>,
    event_tx: mpsc::Sender<WatchEvent>,
}

impl WatchCoordinator {
    fn new(
        watcher: RecommendedWatcher,
        config: WatchConfig,
        event_tx: mpsc::Sender<WatchEvent>,
        input_version: Arc<AtomicU64>,
    ) -> Self {
        Self {
            watcher,
            config,
            workspace: None,
            extra_workspace_roots: Vec::new(),
            cubemx_project_roots: Vec::new(),
            active_build_dir: None,
            build_in_progress: false,
            input_version,
            watched_docs: HashMap::new(),
            parent_dir_refs: HashMap::new(),
            self_writes: HashMap::new(),
            pending_doc_checks: HashSet::new(),
            pending_workspace_dirs: HashSet::new(),
            pending_source_changes: HashMap::new(),
            pending_cubemx_events: Vec::new(),
            pending_immediate_version_checks: Vec::new(),
            event_tx,
        }
    }

    fn add_cubemx_project_root(&mut self, root: PathBuf) {
        let clean = strip_windows_verbatim_prefix(&root);
        let key = FilePathKey::from_path(&clean);
        if !self
            .cubemx_project_roots
            .iter()
            .any(|existing| FilePathKey::from_path(existing) == key)
        {
            self.cubemx_project_roots.push(clean);
        }
    }

    fn is_inside_build_or_meta_dir(&self, path: &Path, ws_root: &Path) -> bool {
        let path_key = FilePathKey::from_path(path);
        if let Some(active_bld) = &self.active_build_dir
            && is_same_or_descendant_key(&path_key, active_bld)
        {
            return true;
        }
        let Ok(rel) = path.strip_prefix(ws_root) else {
            return false;
        };
        let comps: Vec<_> = rel.components().collect();
        for comp in &comps[..comps.len().saturating_sub(1)] {
            let seg = comp.as_os_str().to_string_lossy();
            if seg.eq_ignore_ascii_case(".pinara")
                || seg.eq_ignore_ascii_case("Objects")
                || seg.eq_ignore_ascii_case("Listings")
            {
                return true;
            }
            let lower = seg.to_ascii_lowercase();
            if lower == "build"
                || lower.starts_with("build-")
                || lower.starts_with("build_")
                || lower.starts_with("cmake-build-")
            {
                return true;
            }
        }
        false
    }

    fn emit(&self, event: WatchEvent) {
        let _ = self.event_tx.try_send(event);
    }

    fn workspace_root_for(&self, dir: &Path) -> Option<PathBuf> {
        let (_, ws_root, ws_key) = self.workspace.as_ref()?;
        let dir_key = FilePathKey::from_path(dir);
        std::iter::once((ws_root.as_path(), ws_key))
            .chain(
                self.extra_workspace_roots
                    .iter()
                    .map(|(p, k)| (p.as_path(), k)),
            )
            .filter(|(_, root_key)| is_same_or_descendant_key(&dir_key, root_key))
            .max_by_key(|(_, root_key)| root_key.as_str().len())
            .map(|(root, _)| root.to_path_buf())
    }

    fn is_covered_by_workspace(&self, dir: &Path) -> bool {
        self.workspace_root_for(dir).is_some()
    }

    fn acquire_parent_watch(&mut self, parent: &Path) {
        let cleaned = strip_windows_verbatim_prefix(parent);
        let key = FilePathKey::from_path(&cleaned);
        let entry = self
            .parent_dir_refs
            .entry(key)
            .or_insert_with(|| (cleaned.clone(), 0));
        entry.1 += 1;
        if entry.1 == 1
            && !self.is_covered_by_workspace(&cleaned)
            && let Err(err) = self.watcher.watch(&cleaned, RecursiveMode::NonRecursive)
        {
            self.emit(WatchEvent::WatcherWarning {
                message: pinara_core::tr!(
                    "engine.io.watch_dir_failed",
                    path = cleaned.display(),
                    err = err
                ),
            });
        }
    }

    fn release_parent_watch(&mut self, parent: &Path) {
        let cleaned = strip_windows_verbatim_prefix(parent);
        let key = FilePathKey::from_path(&cleaned);
        let mut remove_watch = false;
        if let Some((_, count)) = self.parent_dir_refs.get_mut(&key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                remove_watch = true;
            }
        }
        if remove_watch
            && let Some((dir_path, _)) = self.parent_dir_refs.remove(&key)
            && !self.is_covered_by_workspace(&dir_path)
        {
            let _ = self.watcher.unwatch(&dir_path);
        }
    }

    fn handle_command(&mut self, cmd: WatchCommand) -> bool {
        match cmd {
            WatchCommand::SetWorkspace { epoch, root } => {
                if let Some((_, old_root, _)) = self.workspace.take() {
                    let _ = self.watcher.unwatch(&old_root);
                }
                for (old_extra, _) in self.extra_workspace_roots.drain(..) {
                    let _ = self.watcher.unwatch(&old_extra);
                }
                self.cubemx_project_roots.clear();
                self.active_build_dir = None;
                self.build_in_progress = false;
                self.pending_workspace_dirs.clear();
                self.pending_source_changes.clear();
                self.pending_cubemx_events.clear();
                self.pending_immediate_version_checks.clear();

                if let Some(root_path) = root {
                    let cleaned = strip_windows_verbatim_prefix(&root_path);
                    let initial_roots = crate::cubemx::discover_cubemx_project_roots_sync(&cleaned);
                    let key = FilePathKey::from_path(&cleaned);
                    match self.watcher.watch(&cleaned, RecursiveMode::Recursive) {
                        Ok(()) => {
                            self.workspace = Some((epoch, cleaned, key));
                            self.cubemx_project_roots = initial_roots;
                        }
                        Err(err) => {
                            self.emit(WatchEvent::WatcherWarning {
                                message: pinara_core::tr!(
                                    "engine.io.watch_workspace_failed",
                                    path = cleaned.display(),
                                    err = err
                                ),
                            });
                        }
                    }
                }

                // Re-ensure any open doc parent dir outside the new workspace is still watched
                let parents: Vec<PathBuf> = self
                    .parent_dir_refs
                    .values()
                    .map(|(p, _)| p.clone())
                    .collect();
                for parent in parents {
                    if !self.is_covered_by_workspace(&parent) {
                        let _ = self.watcher.watch(&parent, RecursiveMode::NonRecursive);
                    }
                }
                true
            }
            WatchCommand::SetExtraWorkspaceRoots { epoch, roots } => {
                let Some((cur_epoch, _, primary_key)) = &self.workspace else {
                    return true;
                };
                if *cur_epoch != epoch {
                    return true;
                }
                let primary_key = primary_key.clone();
                let mut desired = Vec::new();
                let mut seen = HashSet::from([primary_key]);
                for root in roots {
                    let cleaned = strip_windows_verbatim_prefix(&root);
                    let key = FilePathKey::from_path(&cleaned);
                    if seen.insert(key.clone()) {
                        desired.push((cleaned, key));
                    }
                }
                let desired_keys: HashSet<FilePathKey> =
                    desired.iter().map(|(_, k)| k.clone()).collect();
                let old_extras = std::mem::take(&mut self.extra_workspace_roots);
                let mut existing_keys = HashSet::new();
                for (old_path, old_key) in old_extras {
                    if desired_keys.contains(&old_key) {
                        existing_keys.insert(old_key.clone());
                        self.extra_workspace_roots.push((old_path, old_key));
                    } else {
                        let _ = self.watcher.unwatch(&old_path);
                    }
                }
                for (new_path, new_key) in desired {
                    if existing_keys.contains(&new_key) {
                        continue;
                    }
                    match self.watcher.watch(&new_path, RecursiveMode::Recursive) {
                        Ok(()) => {
                            self.extra_workspace_roots.push((new_path, new_key));
                        }
                        Err(err) => {
                            self.emit(WatchEvent::WatcherWarning {
                                message: pinara_core::tr!(
                                    "engine.io.watch_workspace_failed",
                                    path = new_path.display(),
                                    err = err
                                ),
                            });
                        }
                    }
                }
                let parents: Vec<PathBuf> = self
                    .parent_dir_refs
                    .values()
                    .map(|(p, _)| p.clone())
                    .collect();
                for parent in parents {
                    if !self.is_covered_by_workspace(&parent) {
                        let _ = self.watcher.watch(&parent, RecursiveMode::NonRecursive);
                    }
                }
                true
            }
            WatchCommand::WatchDocument { path, fingerprint } => {
                let cleaned = strip_windows_verbatim_prefix(&path);
                let key = FilePathKey::from_path(&cleaned);
                if let Some(existing) = self.watched_docs.get_mut(&key) {
                    existing.path = cleaned;
                    existing.last_known_fp = fingerprint;
                    existing.last_reported_fp = None;
                    existing.reported_removed = false;
                } else {
                    let parent_dir = cleaned
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(PathBuf::from);
                    if let Some(parent) = &parent_dir {
                        self.acquire_parent_watch(parent);
                    }
                    self.watched_docs.insert(
                        key,
                        WatchedDocState {
                            path: cleaned,
                            parent_dir,
                            last_known_fp: fingerprint,
                            last_reported_fp: None,
                            reported_removed: false,
                        },
                    );
                }
                true
            }
            WatchCommand::UnwatchDocument { path } => {
                let cleaned = strip_windows_verbatim_prefix(&path);
                let key = FilePathKey::from_path(&cleaned);
                self.pending_doc_checks.remove(&key);
                if let Some(removed) = self.watched_docs.remove(&key)
                    && let Some(parent) = removed.parent_dir
                {
                    self.release_parent_watch(&parent);
                }
                true
            }
            WatchCommand::UpdateDocumentFingerprint { path, fingerprint } => {
                let cleaned = strip_windows_verbatim_prefix(&path);
                let key = FilePathKey::from_path(&cleaned);
                if let Some(doc) = self.watched_docs.get_mut(&key) {
                    doc.last_known_fp = fingerprint;
                    doc.last_reported_fp = None;
                    doc.reported_removed = false;
                }
                true
            }
            WatchCommand::BeginSelfWrite { path } => {
                let cleaned = strip_windows_verbatim_prefix(&path);
                let key = FilePathKey::from_path(&cleaned);
                let rec = self.self_writes.entry(key).or_default();
                rec.in_flight = rec.in_flight.saturating_add(1);
                true
            }
            WatchCommand::FinishSelfWrite {
                path,
                saved_fingerprint,
            } => {
                let cleaned = strip_windows_verbatim_prefix(&path);
                let key = FilePathKey::from_path(&cleaned);
                let expires_at = Instant::now() + self.config.self_write_ttl;
                let rec = self.self_writes.entry(key.clone()).or_default();
                rec.in_flight = rec.in_flight.saturating_sub(1);
                if let Some(fp) = saved_fingerprint {
                    rec.recent_fingerprints.push((fp.clone(), expires_at));
                    if let Some(doc) = self.watched_docs.get_mut(&key) {
                        doc.last_known_fp = fp;
                        doc.last_reported_fp = None;
                        doc.reported_removed = false;
                    }
                }
                true
            }
            WatchCommand::SetBuildInProgress { active } => {
                self.build_in_progress = active;
                true
            }
            WatchCommand::SetCubeMxProjectRoots { epoch, roots } => {
                if self
                    .workspace
                    .as_ref()
                    .is_some_and(|(cur_epoch, _, _)| *cur_epoch == epoch)
                {
                    self.cubemx_project_roots.clear();
                    for root in roots {
                        if self.is_covered_by_workspace(&root) {
                            self.add_cubemx_project_root(root);
                        }
                    }
                }
                true
            }
            WatchCommand::SetActiveBuildDir { build_dir } => {
                self.active_build_dir =
                    build_dir.map(|p| FilePathKey::from_path(&strip_windows_verbatim_prefix(&p)));
                true
            }
            WatchCommand::Shutdown => false,
        }
    }

    fn handle_raw_event(&mut self, event: Event) -> (bool, bool) {
        if matches!(event.kind, EventKind::Access(_)) {
            return (false, false);
        }

        let is_structural = matches!(
            event.kind,
            EventKind::Create(_)
                | EventKind::Remove(_)
                | EventKind::Modify(notify::event::ModifyKind::Name(_))
        );
        let is_content_or_structural = is_structural
            || matches!(
                event.kind,
                EventKind::Modify(
                    notify::event::ModifyKind::Any | notify::event::ModifyKind::Data(_)
                )
            );

        let mut queued_any = false;
        let mut queued_cubemx = false;

        for raw_path in event.paths {
            let cleaned = strip_windows_verbatim_prefix(&raw_path);
            if is_pinara_temp_file(&cleaned) {
                continue;
            }

            let key = FilePathKey::from_path(&cleaned);

            if self.watched_docs.contains_key(&key) {
                self.pending_doc_checks.insert(key.clone());
                queued_any = true;
            } else {
                // If an ancestor directory of a watched document was renamed/deleted, re-check it
                for (doc_key, doc_state) in &self.watched_docs {
                    if is_same_or_descendant_key(doc_key, &key) {
                        self.pending_doc_checks.insert(doc_key.clone());
                        queued_any = true;
                        let _ = &doc_state.path;
                    }
                }
            }

            let mut cubemx_role = None;
            if is_content_or_structural
                && !self.is_self_write_in_flight(&key)
                && let Some((_, ws_root, _)) = &self.workspace
                && !is_inside_ignored_dir(&cleaned, ws_root)
                && self.is_covered_by_workspace(&cleaned)
            {
                let ws_root_clone = ws_root.clone();
                if let Some(role) = classify_cubemx_path_for_project_roots(
                    &ws_root_clone,
                    &cleaned,
                    &self.cubemx_project_roots,
                ) {
                    cubemx_role = Some(role);
                    if role == CubeMxFileRole::IocSpec
                        && let Some(parent) = cleaned.parent()
                    {
                        self.add_cubemx_project_root(parent.to_path_buf());
                    }
                    let now_ms = crate::persistence::current_unix_ms();
                    self.pending_cubemx_events
                        .push((cleaned.clone(), role, now_ms));
                    queued_cubemx = true;
                }

                // Advance workspace input version immediately upon source or build-descriptor
                // modification, independent of debounce and deferred CubeMX regeneration queues.
                if !self.is_inside_build_or_meta_dir(&cleaned, &ws_root_clone)
                    && (is_firmware_source(&cleaned) || cubemx_role.is_some())
                {
                    if !self.self_writes.contains_key(&key) {
                        self.input_version.fetch_add(1, Ordering::SeqCst);
                    } else {
                        self.pending_immediate_version_checks.push(cleaned.clone());
                    }
                }
            }

            // Open documents already report verified changes and suppress our own saves.
            let source_change = !self.watched_docs.contains_key(&key)
                && is_firmware_source(&cleaned)
                && is_content_or_structural;
            if (is_structural || source_change)
                && let Some(matched_root) = self.workspace_root_for(&cleaned)
                && !is_inside_ignored_dir(&cleaned, &matched_root)
            {
                if source_change {
                    self.pending_source_changes
                        .insert(cleaned.clone(), crate::persistence::current_unix_ms());
                    queued_any = true;
                }
                if !is_structural {
                    continue;
                }
                let affected_dir = cleaned
                    .parent()
                    .filter(|p| self.is_covered_by_workspace(p))
                    .map(PathBuf::from)
                    .unwrap_or(matched_root);
                if self.pending_workspace_dirs.len() < self.config.max_affected_dirs_per_batch {
                    self.pending_workspace_dirs.insert(affected_dir);
                }
                queued_any = true;
            }
        }

        (queued_any, queued_cubemx)
    }

    fn prune_expired_self_writes(&mut self) {
        let now = Instant::now();
        self.self_writes.retain(|_, rec| {
            rec.recent_fingerprints.retain(|(_, exp)| *exp > now);
            rec.in_flight > 0 || !rec.recent_fingerprints.is_empty()
        });
    }

    fn is_self_write_in_flight(&self, key: &FilePathKey) -> bool {
        self.self_writes
            .get(key)
            .is_some_and(|rec| rec.in_flight > 0)
    }

    fn matches_recent_self_write(&self, key: &FilePathKey, fp: &DiskFingerprint) -> bool {
        let now = Instant::now();
        self.self_writes.get(key).is_some_and(|rec| {
            rec.recent_fingerprints
                .iter()
                .any(|(recorded, exp)| *exp > now && recorded == fp)
        })
    }

    async fn verify_immediate_version_checks(&mut self) {
        if self.pending_immediate_version_checks.is_empty() {
            return;
        }
        self.prune_expired_self_writes();
        let candidates = std::mem::take(&mut self.pending_immediate_version_checks);
        for path in candidates {
            let key = FilePathKey::from_path(&path);
            if self.is_self_write_in_flight(&key) {
                continue;
            }
            if !self.self_writes.contains_key(&key) {
                self.input_version.fetch_add(1, Ordering::SeqCst);
                continue;
            }
            match read_bytes_with_transient_retry(&path).await {
                DiskReadOutcome::Present(bytes) => {
                    let fp = DiskFingerprint::from_bytes(&bytes);
                    if !self.matches_recent_self_write(&key, &fp) {
                        self.input_version.fetch_add(1, Ordering::SeqCst);
                    }
                }
                DiskReadOutcome::NotFound => {
                    self.input_version.fetch_add(1, Ordering::SeqCst);
                }
                DiskReadOutcome::BusyRetry => {
                    self.input_version.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    async fn flush_pending(&mut self) -> bool {
        self.prune_expired_self_writes();

        let doc_keys: Vec<FilePathKey> = self.pending_doc_checks.drain().collect();
        let mut retry_needed = false;

        for key in doc_keys {
            if self.is_self_write_in_flight(&key) {
                // Re-queue until in-flight save completes
                self.pending_doc_checks.insert(key);
                retry_needed = true;
                continue;
            }

            let Some(path) = self.watched_docs.get(&key).map(|d| d.path.clone()) else {
                continue;
            };

            match read_bytes_with_transient_retry(&path).await {
                DiskReadOutcome::Present(bytes) => {
                    let current_fp = DiskFingerprint::from_bytes(&bytes);
                    let suppressed_by_recent = self.matches_recent_self_write(&key, &current_fp);
                    let should_emit = {
                        let Some(doc) = self.watched_docs.get_mut(&key) else {
                            continue;
                        };
                        if current_fp == doc.last_known_fp || suppressed_by_recent {
                            doc.last_known_fp = current_fp.clone();
                            doc.last_reported_fp = None;
                            doc.reported_removed = false;
                            false
                        } else if doc.last_reported_fp.as_ref() == Some(&current_fp) {
                            false
                        } else {
                            doc.last_reported_fp = Some(current_fp.clone());
                            doc.reported_removed = false;
                            true
                        }
                    };

                    if should_emit {
                        let disk_metadata = read_disk_metadata(&path).await;
                        self.emit(WatchEvent::DocumentExternallyModified {
                            path,
                            path_key: key,
                            disk_fingerprint: current_fp,
                            disk_metadata,
                        });
                    }
                }
                DiskReadOutcome::NotFound => {
                    let should_emit = {
                        let Some(doc) = self.watched_docs.get_mut(&key) else {
                            continue;
                        };
                        if doc.reported_removed {
                            false
                        } else {
                            doc.reported_removed = true;
                            doc.last_reported_fp = None;
                            true
                        }
                    };
                    if should_emit {
                        self.emit(WatchEvent::DocumentExternallyRemoved {
                            path,
                            path_key: key,
                        });
                    }
                }
                DiskReadOutcome::BusyRetry => {
                    self.pending_doc_checks.insert(key);
                    retry_needed = true;
                }
            }
        }

        if (!self.pending_workspace_dirs.is_empty() || !self.pending_source_changes.is_empty())
            && let Some((epoch, _, _)) = &self.workspace
        {
            let mut dirs: Vec<PathBuf> = self.pending_workspace_dirs.drain().collect();
            dirs.sort();
            let source_changes = std::mem::take(&mut self.pending_source_changes);
            self.emit(WatchEvent::WorkspaceChanged {
                epoch: *epoch,
                affected_dirs: dirs,
                source_changes,
            });
        } else {
            self.pending_workspace_dirs.clear();
        }

        retry_needed
    }

    async fn flush_cubemx(&mut self) -> bool {
        self.prune_expired_self_writes();
        if self.pending_cubemx_events.is_empty() || self.build_in_progress {
            return false;
        }
        let Some((epoch, _, _)) = self
            .workspace
            .as_ref()
            .map(|(e, r, k)| (*e, r.clone(), k.clone()))
        else {
            self.pending_cubemx_events.clear();
            return false;
        };

        let raw_events = std::mem::take(&mut self.pending_cubemx_events);
        let mut retry_events = Vec::new();
        let mut batch = CubeMxRegenerationBatch::default();

        for (path, role, observed_ms) in raw_events {
            let key = FilePathKey::from_path(&path);
            if self.is_self_write_in_flight(&key) {
                retry_events.push((path, role, observed_ms));
                continue;
            }
            if self.self_writes.contains_key(&key) {
                match read_bytes_with_transient_retry(&path).await {
                    DiskReadOutcome::Present(bytes) => {
                        let fp = DiskFingerprint::from_bytes(&bytes);
                        if self.matches_recent_self_write(&key, &fp) {
                            continue;
                        }
                    }
                    DiskReadOutcome::BusyRetry => {
                        retry_events.push((path, role, observed_ms));
                        continue;
                    }
                    DiskReadOutcome::NotFound => {}
                }
            }
            batch.record_path(path, role, observed_ms);
        }

        if !retry_events.is_empty() {
            // Keep confirmed external entries together with retrying paths so one complete batch emits.
            for p in batch.ioc_files {
                retry_events.push((p, CubeMxFileRole::IocSpec, batch.first_observed_ms));
            }
            for p in batch.build_descriptors {
                retry_events.push((p, CubeMxFileRole::BuildDescriptor, batch.first_observed_ms));
            }
            for p in batch.generated_sources {
                retry_events.push((p, CubeMxFileRole::GeneratedSource, batch.first_observed_ms));
            }
            self.pending_cubemx_events = retry_events;
            return true;
        }

        if !batch.is_empty() {
            batch.settled_at_ms = crate::persistence::current_unix_ms();
            self.emit(WatchEvent::CubeMxRegenerated { epoch, batch });
        }
        false
    }
}

/// Workspace inputs for which an editor or filesystem change can affect firmware and symbols.
pub fn is_firmware_source(path: &Path) -> bool {
    pinara_core::lsp_language_id_for_path(path).is_some()
        || matches!(
            path.extension()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("s" | "asm" | "inc" | "ld" | "sct" | "icf" | "cmake" | "ioc" | "uvprojx")
        )
        || matches!(
            path.file_name().and_then(|s| s.to_str()),
            Some(
                "CMakeLists.txt"
                    | "CMakePresets.json"
                    | "CMakeUserPresets.json"
                    | "Makefile"
                    | "makefile"
                    | "GNUmakefile"
                    | "sdkconfig.defaults"
                    | "partitions.csv"
            )
        )
}

enum DiskReadOutcome {
    Present(Vec<u8>),
    NotFound,
    BusyRetry,
}

async fn read_bytes_with_transient_retry(path: &Path) -> DiskReadOutcome {
    match tokio::fs::read(path).await {
        Ok(bytes) => DiskReadOutcome::Present(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // Brief retry in case an external editor is mid-atomic-rename
            tokio::time::sleep(Duration::from_millis(25)).await;
            match tokio::fs::read(path).await {
                Ok(bytes) => DiskReadOutcome::Present(bytes),
                Err(err2) if err2.kind() == std::io::ErrorKind::NotFound => {
                    DiskReadOutcome::NotFound
                }
                Err(_) => DiskReadOutcome::BusyRetry,
            }
        }
        Err(_) => DiskReadOutcome::BusyRetry,
    }
}

async fn run_watch_loop(
    watcher: RecommendedWatcher,
    config: WatchConfig,
    mut cmd_rx: mpsc::UnboundedReceiver<WatchCommand>,
    mut raw_rx: mpsc::UnboundedReceiver<notify::Result<Event>>,
    event_tx: mpsc::Sender<WatchEvent>,
    cancel: CancelToken,
    input_version: Arc<AtomicU64>,
) {
    let mut coord = WatchCoordinator::new(watcher, config, event_tx, input_version);
    let mut debounce_deadline: Option<tokio::time::Instant> = None;
    let mut cubemx_deadline: Option<tokio::time::Instant> = None;

    loop {
        if cancel.is_cancelled() {
            break;
        }

        tokio::select! {
            _ = cancel.cancelled() => {
                break;
            }
            maybe_cmd = cmd_rx.recv() => {
                match maybe_cmd {
                    Some(cmd) => {
                        let released_build = matches!(
                            cmd,
                            WatchCommand::SetBuildInProgress { active: false }
                        );
                        let reset_ws = matches!(cmd, WatchCommand::SetWorkspace { .. });
                        if !coord.handle_command(cmd) {
                            break;
                        }
                        if reset_ws {
                            debounce_deadline = None;
                            cubemx_deadline = None;
                        } else if released_build
                            && !coord.pending_cubemx_events.is_empty()
                            && cubemx_deadline.is_none()
                        {
                            cubemx_deadline = Some(
                                tokio::time::Instant::now() + Duration::from_millis(40),
                            );
                        }
                    }
                    None => break,
                }
            }
            maybe_raw = raw_rx.recv() => {
                match maybe_raw {
                    Some(Ok(event)) => {
                        let (queued_std, queued_cubemx) = coord.handle_raw_event(event);
                        coord.verify_immediate_version_checks().await;
                        if queued_std {
                            debounce_deadline = Some(tokio::time::Instant::now() + coord.config.debounce);
                        }
                        if queued_cubemx {
                            cubemx_deadline = Some(
                                tokio::time::Instant::now() + coord.config.cubemx_debounce,
                            );
                        }
                    }
                    Some(Err(err)) => {
                        coord.emit(WatchEvent::WatcherWarning {
                            message: pinara_core::tr!("engine.io.watch_event_error", err = err),
                        });
                    }
                    None => break,
                }
            }
            _ = async {
                match debounce_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                debounce_deadline = None;
                if coord.flush_pending().await {
                    debounce_deadline = Some(tokio::time::Instant::now() + coord.config.debounce);
                }
            }
            _ = async {
                match cubemx_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                cubemx_deadline = None;
                if coord.build_in_progress {
                    // Hold pending_cubemx_events until SetBuildInProgress { active: false }
                } else if coord.flush_cubemx().await {
                    cubemx_deadline = Some(
                        tokio::time::Instant::now() + coord.config.debounce,
                    );
                }
            }
        }
    }
    // `coord` (including `RecommendedWatcher`) drops here, closing all OS handles cleanly.
}

fn is_pinara_temp_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.contains(".pinara-tmp-"))
}

fn is_same_or_descendant_key(candidate: &FilePathKey, ancestor: &FilePathKey) -> bool {
    let c = candidate.as_str();
    let a = ancestor.as_str();
    c == a || (c.starts_with(a) && c.as_bytes().get(a.len()).is_some_and(|b| *b == b'\\'))
}

fn is_inside_ignored_dir(path: &Path, ws_root: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(ws_root) else {
        return false;
    };
    for comp in rel.components() {
        let name = comp.as_os_str().to_string_lossy();
        if DEFAULT_IGNORED_DIRS
            .iter()
            .any(|ignored| name.eq_ignore_ascii_case(ignored))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_io::{load_document, save_document_atomic};
    use pinara_core::DocumentId;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_watch_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-watch-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp watch dir");
        dir
    }

    fn fast_watch_config() -> WatchConfig {
        WatchConfig {
            debounce: Duration::from_millis(50),
            cubemx_debounce: Duration::from_millis(140),
            self_write_ttl: Duration::from_millis(800),
            event_channel_capacity: 64,
            max_affected_dirs_per_batch: 16,
        }
    }

    #[tokio::test]
    async fn self_atomic_save_is_suppressed_while_external_modify_and_delete_are_detected() {
        let dir = unique_watch_dir("self-vs-ext");
        let file = dir.join("main.c");
        tokio::fs::write(&file, b"int x = 1;\r\n").await.unwrap();

        let loaded = load_document(DocumentId(1), file.clone(), None)
            .await
            .unwrap();

        let handle = tokio::runtime::Handle::current();
        let (service, mut rx) =
            FileWatchService::start(&handle, fast_watch_config()).expect("start watch service");
        service.watch_document(
            loaded.meta.path.clone(),
            loaded.meta.disk_fingerprint.clone(),
        );
        // Let OS watch settle
        tokio::time::sleep(Duration::from_millis(80)).await;

        // 1. In-app atomic save MUST NOT emit any DocumentExternallyModified event
        service.begin_self_write(loaded.meta.path.clone());
        let saved = save_document_atomic(
            &loaded.meta.path,
            Some(&loaded.meta.disk_fingerprint),
            "int x = 2;\n",
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .await
        .expect("self save");
        service.finish_self_write(loaded.meta.path.clone(), Some(saved.fingerprint.clone()));

        let spurious = tokio::time::timeout(Duration::from_millis(350), rx.recv()).await;
        assert!(
            spurious.is_err(),
            "in-app atomic save must NOT trigger external modification event, got: {spurious:?}"
        );

        // 2. External modification on disk MUST emit DocumentExternallyModified with new fingerprint
        tokio::fs::write(&loaded.meta.path, b"int x = 999;\r\n")
            .await
            .unwrap();
        let ext_event = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match rx.recv().await {
                    Some(ev @ WatchEvent::DocumentExternallyModified { .. }) => break ev,
                    Some(_) => continue,
                    None => panic!("watch channel closed unexpectedly"),
                }
            }
        })
        .await
        .expect("must detect external modification");

        match ext_event {
            WatchEvent::DocumentExternallyModified {
                path_key,
                disk_fingerprint,
                ..
            } => {
                assert_eq!(path_key, loaded.meta.path_key);
                assert_eq!(
                    disk_fingerprint,
                    DiskFingerprint::from_bytes(b"int x = 999;\r\n")
                );
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // 3. External deletion MUST emit DocumentExternallyRemoved
        tokio::fs::remove_file(&loaded.meta.path).await.unwrap();
        let del_event = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match rx.recv().await {
                    Some(ev @ WatchEvent::DocumentExternallyRemoved { .. }) => break ev,
                    Some(_) => continue,
                    None => panic!("watch channel closed unexpectedly"),
                }
            }
        })
        .await
        .expect("must detect external deletion");
        assert!(matches!(
            del_event,
            WatchEvent::DocumentExternallyRemoved { .. }
        ));

        service.shutdown();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn workspace_watch_reports_external_file_creation_and_ignores_git_dir() {
        let dir = unique_watch_dir("ws-create");
        let git_dir = dir.join(".git");
        tokio::fs::create_dir_all(&git_dir).await.unwrap();

        let handle = tokio::runtime::Handle::current();
        let (service, mut rx) =
            FileWatchService::start(&handle, fast_watch_config()).expect("start watch service");
        service.set_workspace(WorkspaceEpoch(7), Some(dir.clone()));
        tokio::time::sleep(Duration::from_millis(80)).await;

        // Writes inside .git must be ignored
        tokio::fs::write(git_dir.join("index.lock"), b"lock")
            .await
            .unwrap();
        let ignored = tokio::time::timeout(Duration::from_millis(250), rx.recv()).await;
        assert!(
            ignored.is_err(),
            ".git changes must be ignored, got: {ignored:?}"
        );

        // Creating a real source file in workspace must emit WorkspaceChanged with matching epoch
        tokio::fs::write(dir.join("new_driver.c"), b"int d = 1;\n")
            .await
            .unwrap();
        let ws_event = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match rx.recv().await {
                    Some(ev @ WatchEvent::WorkspaceChanged { .. }) => break ev,
                    Some(_) => continue,
                    None => panic!("watch channel closed unexpectedly"),
                }
            }
        })
        .await
        .expect("must detect workspace creation");

        match ws_event {
            WatchEvent::WorkspaceChanged {
                epoch,
                affected_dirs,
                source_changes,
            } => {
                assert_eq!(epoch, WorkspaceEpoch(7));
                assert!(!affected_dirs.is_empty());
                assert!(source_changes.contains_key(&dir.join("new_driver.c")));
            }
            other => panic!("unexpected event: {other:?}"),
        }

        service.shutdown();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn cubemx_burst_coalesces_defers_during_build_and_ignores_self_saves() {
        let dir = unique_watch_dir("cubemx-regen");
        let core_src = dir.join("Core").join("Src");
        let core_inc = dir.join("Core").join("Inc");
        let cmake_mx = dir.join("cmake").join("stm32cubemx");
        tokio::fs::create_dir_all(&core_src).await.unwrap();
        tokio::fs::create_dir_all(&core_inc).await.unwrap();
        tokio::fs::create_dir_all(&cmake_mx).await.unwrap();

        let ioc = dir.join("Board.ioc");
        let main_c = core_src.join("main.c");
        tokio::fs::write(&ioc, b"Mcu.Family=STM32F1\n")
            .await
            .unwrap();
        tokio::fs::write(&main_c, b"int main(void) { return 0; }\n")
            .await
            .unwrap();

        let loaded_main = load_document(DocumentId(9), main_c.clone(), None)
            .await
            .unwrap();

        let handle = tokio::runtime::Handle::current();
        let (service, mut rx) =
            FileWatchService::start(&handle, fast_watch_config()).expect("start watch service");
        service.set_workspace(WorkspaceEpoch(11), Some(dir.clone()));
        service.watch_document(
            loaded_main.meta.path.clone(),
            loaded_main.meta.disk_fingerprint.clone(),
        );
        tokio::time::sleep(Duration::from_millis(80)).await;

        // 1. In-app atomic save of Core/Src/main.c MUST NOT emit CubeMxRegenerated
        service.begin_self_write(main_c.clone());
        let saved = save_document_atomic(
            &main_c,
            Some(&loaded_main.meta.disk_fingerprint),
            "int main(void) { return 1; }\n",
            loaded_main.meta.encoding,
            loaded_main.meta.line_ending,
        )
        .await
        .unwrap();
        service.finish_self_write(main_c.clone(), Some(saved.fingerprint));

        let spurious = tokio::time::timeout(Duration::from_millis(320), async {
            loop {
                match rx.recv().await {
                    Some(ev @ WatchEvent::CubeMxRegenerated { .. }) => break ev,
                    Some(_) => continue,
                    None => panic!("watch channel closed"),
                }
            }
        })
        .await;
        assert!(
            spurious.is_err(),
            "in-app save inside Core/Src must NOT emit CubeMxRegenerated: {spurious:?}"
        );

        // 2. While a build is active, a multi-file CubeMX burst is held and coalesced into ONE batch
        service.set_build_in_progress(true);
        tokio::time::sleep(Duration::from_millis(20)).await;

        tokio::fs::write(&ioc, b"Mcu.Family=STM32F1\nUSART1.Mode=Asynchronous\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        tokio::fs::write(core_inc.join("usart.h"), b"#pragma once\n")
            .await
            .unwrap();
        tokio::fs::write(
            core_src.join("usart.c"),
            b"void MX_USART1_UART_Init(void) {}\n",
        )
        .await
        .unwrap();
        tokio::fs::write(
            cmake_mx.join("CMakeLists.txt"),
            b"target_sources(stm32cubemx INTERFACE ../../Core/Src/usart.c)\n",
        )
        .await
        .unwrap();

        // Even after cubemx_debounce elapses, CubeMxRegenerated must stay deferred while build_in_progress == true
        let premature = tokio::time::timeout(Duration::from_millis(280), async {
            loop {
                match rx.recv().await {
                    Some(ev @ WatchEvent::CubeMxRegenerated { .. }) => break ev,
                    Some(_) => continue,
                    None => panic!("watch channel closed"),
                }
            }
        })
        .await;
        assert!(
            premature.is_err(),
            "CubeMxRegenerated must defer while build_in_progress is true"
        );

        // Releasing build_in_progress immediately flushes the single coalesced batch
        service.set_build_in_progress(false);
        let regen = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match rx.recv().await {
                    Some(ev @ WatchEvent::CubeMxRegenerated { .. }) => break ev,
                    Some(_) => continue,
                    None => panic!("watch channel closed"),
                }
            }
        })
        .await
        .expect("coalesced CubeMxRegenerated after build finishes");

        match regen {
            WatchEvent::CubeMxRegenerated { epoch, batch } => {
                assert_eq!(epoch, WorkspaceEpoch(11));
                assert_eq!(batch.ioc_files.len(), 1);
                assert!(!batch.build_descriptors.is_empty());
                assert!(batch.generated_sources.len() >= 2);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        service.shutdown();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn subdirectory_ioc_project_root_emits_cubemx_batch_without_ioc_rewrite_and_bumps_input_version_immediately()
     {
        let dir = unique_watch_dir("subdir-ioc-regen");
        let board_dir = dir.join("Board");
        let core_src = board_dir.join("Core").join("Src");
        let core_inc = board_dir.join("Core").join("Inc");
        let build_dir = board_dir.join("build");
        tokio::fs::create_dir_all(&core_src).await.unwrap();
        tokio::fs::create_dir_all(&core_inc).await.unwrap();
        tokio::fs::create_dir_all(&build_dir).await.unwrap();

        tokio::fs::write(board_dir.join("Demo.ioc"), b"Mcu.Family=STM32F4\n")
            .await
            .unwrap();
        tokio::fs::write(core_src.join("main.c"), b"int main(void) { return 0; }\n")
            .await
            .unwrap();
        tokio::fs::write(board_dir.join("Makefile"), b"TARGET = board\nall:\n")
            .await
            .unwrap();

        let handle = tokio::runtime::Handle::current();
        let input_ver = Arc::new(AtomicU64::new(1));
        let mut cfg = fast_watch_config();
        cfg.debounce = Duration::from_millis(250);
        cfg.cubemx_debounce = Duration::from_millis(350);
        let (service, mut rx) =
            FileWatchService::start_with_input_version(&handle, cfg, input_ver.clone())
                .expect("start watch service");
        service.set_workspace(WorkspaceEpoch(21), Some(dir.clone()));
        service.set_active_build_dir(Some(build_dir.clone()));
        tokio::time::sleep(Duration::from_millis(80)).await;

        let baseline_ver = service.input_version();
        service.set_build_in_progress(true);
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Writes inside active build dir must NOT advance workspace input version.
        tokio::fs::write(build_dir.join("generated.c"), b"int build_tmp = 1;\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            service.input_version(),
            baseline_ver,
            "build-directory output must not advance workspace input version"
        );

        // Modify ONLY generated source & Makefile under 1st-level subdirectory `.ioc` project (do NOT rewrite Demo.ioc).
        tokio::fs::write(
            core_src.join("tim.c"),
            b"void MX_TIM2_Init(void) { /* subdir regen */ }\n",
        )
        .await
        .unwrap();
        tokio::fs::write(
            board_dir.join("Makefile"),
            b"TARGET = board\nC_SOURCES = Core/Src/main.c Core/Src/tim.c\nall:\n",
        )
        .await
        .unwrap();

        // Input version must advance immediately BEFORE debounce or deferred CubeMxRegenerated flush!
        tokio::time::timeout(Duration::from_millis(180), async {
            while service.input_version() <= baseline_ver {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("input_version must advance immediately independent of watcher debounce");

        service.set_build_in_progress(false);
        let regen = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match rx.recv().await {
                    Some(ev @ WatchEvent::CubeMxRegenerated { .. }) => break ev,
                    Some(_) => continue,
                    None => panic!("watch channel closed"),
                }
            }
        })
        .await
        .expect("subdirectory CubeMxRegenerated batch without .ioc rewrite");

        match regen {
            WatchEvent::CubeMxRegenerated { epoch, batch } => {
                assert_eq!(epoch, WorkspaceEpoch(21));
                assert!(
                    batch.ioc_files.is_empty(),
                    "test intentionally did not rewrite Board/Demo.ioc"
                );
                assert!(
                    batch
                        .build_descriptors
                        .iter()
                        .any(|p| p.ends_with("Board\\Makefile") || p.ends_with("Board/Makefile")),
                    "expected Board/Makefile in build_descriptors, got: {:?}",
                    batch.build_descriptors
                );
                assert!(
                    batch.generated_sources.iter().any(|p| p.ends_with("tim.c")),
                    "expected Board/Core/Src/tim.c in generated_sources, got: {:?}",
                    batch.generated_sources
                );
            }
            other => panic!("unexpected event: {other:?}"),
        }

        service.shutdown();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
