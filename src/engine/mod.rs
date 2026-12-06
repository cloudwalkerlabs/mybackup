//! Rustic adapter. The only module allowed to use `rustic_core` / `rustic_backend` types.
//!
//! All functions here are **blocking** and may run for hours. Callers must invoke them from
//! dedicated blocking workers, never from async runtime threads (PLAN.md §2). In particular
//! the opendal (S3) and REST backends drive their own internal Tokio runtimes and panic if
//! entered from inside another runtime's worker thread.
//!
//! Handles are per-operation: open a repository, run one operation, drop it. Repository
//! handles are not shared between concurrent operations.

mod control;
mod error;
mod location;
mod restore;

use std::ffi::OsString;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::{Span, Timestamp, Zoned};
use rustic_core::repofile::{Node, NodeType, SnapshotFile};
use rustic_core::{
    BackupOptions, CheckOptions, ConfigOptions, Credentials, FileType, IndexedFullStatus,
    KeepOptions, KeyOptions, LocalDestination, LocalSource, LsOptions, OpenStatus, PruneOptions,
    ReadBackend, Repository, RepositoryBackends, RepositoryOptions, RestoreOptions, RusticResult,
    SnapshotGroupCriterion, SnapshotOptions,
};

pub use control::{
    BackupProgressSnapshot, CancelToken, OpContext, ProgressHandle, ProgressSnapshot,
};
pub use error::{EngineError, EngineResult, ErrorCategory};
pub use location::{BackendSpec, RepoSpec, RestAuth, Secret};
pub use restore::{ConflictPolicy, RestoreDone, RestoreInspection, create_dirs_nofollow};

use control::{CancelPolicy, CancellableSource, GuardedBackend, ProgressBridge};

/// Reserved tag prefix carrying the stable source UUID (PLAN.md §3).
pub const SOURCE_TAG_PREFIX: &str = "bm-source:";
/// Reserved tag prefix carrying the run UUID, used for post-crash reconciliation only.
pub const RUN_TAG_PREFIX: &str = "bm-run:";

// ---- Public data types (no Rustic types leak) -------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoInfo {
    /// Repository identity from the Rustic config file (full hex).
    pub repository_id: String,
    pub format_version: u32,
}

#[derive(Debug, Clone)]
pub struct BackupRequest {
    pub source_id: String,
    pub run_id: Option<String>,
    pub paths: Vec<PathBuf>,
    /// Gitignore-style exclude globs.
    pub excludes: Vec<String>,
    pub hostname: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BackupOutcome {
    pub snapshot_id: String,
    /// Files/dirs Rustic could not read. Non-zero means the snapshot is *incomplete*
    /// and must not count as a fully healthy backup (PLAN.md §8).
    pub item_errors: u64,
    pub files_new: u64,
    pub files_changed: u64,
    pub files_unmodified: u64,
    /// Logical bytes read from the source.
    pub bytes_processed: u64,
    /// Physical bytes added to the repository (after dedup and compression).
    pub bytes_added_packed: u64,
    pub parent_snapshot_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SnapshotInfo {
    pub id: String,
    pub time: Timestamp,
    pub hostname: String,
    pub paths: Vec<String>,
    pub tags: Vec<String>,
    /// Parsed from the reserved source tag; `None` for external/unmanaged snapshots.
    pub source_id: Option<String>,
    pub run_id: Option<String>,
    pub item_errors: Option<u64>,
    /// Totals recorded by the program that wrote the snapshot, when available.
    pub summary: Option<SnapshotTotals>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotTotals {
    pub files: u64,
    pub dirs: u64,
    /// Logical bytes of the files in the snapshot.
    pub bytes: u64,
    pub backup_start: Timestamp,
    pub backup_end: Timestamp,
}

/// A regular file resolved inside a snapshot, ready to be streamed.
#[derive(Debug, Clone)]
pub struct FileHandle {
    node: Node,
    pub name: OsString,
    pub size: u64,
    pub mtime: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone)]
pub struct DirEntry {
    /// Raw file name; may not be valid UTF-8.
    pub name: OsString,
    pub kind: EntryKind,
    pub size: u64,
    pub mtime: Option<Timestamp>,
    pub mode: Option<u32>,
    pub has_children: bool,
    /// Symlink target (raw bytes), not followed.
    pub link_target: Option<OsString>,
}

#[derive(Debug, Clone, Default)]
pub struct Retention {
    pub last: Option<u32>,
    pub hourly: Option<u32>,
    pub daily: Option<u32>,
    pub weekly: Option<u32>,
    pub monthly: Option<u32>,
    pub yearly: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ForgetDecision {
    pub snapshot_id: String,
    pub time: Timestamp,
    pub keep: bool,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PruneSummary {
    pub packs_to_remove: u64,
    pub packs_to_repack: u64,
    pub packs_kept: u64,
    /// Pack files present in storage but in no index (e.g. left by an interrupted backup).
    pub packs_unreferenced: u64,
    pub bytes_unreferenced: u64,
    /// Bytes of blob data no snapshot references.
    pub bytes_unused: u64,
    /// Packs already marked for deletion that are now old enough to remove.
    pub marked_packs_to_remove: u64,
    /// Packs previously marked that are referenced again and will be recovered.
    pub marked_packs_to_recover: u64,
}

#[derive(Debug, Clone)]
pub struct RestoreSummary {
    pub files_to_restore: u64,
    pub files_unchanged: u64,
    pub files_to_modify: u64,
    pub dirs_to_restore: u64,
    pub bytes_to_restore: u64,
    pub bytes_matched: u64,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckDepth {
    /// Structure, index and pack headers; no pack data read.
    Metadata,
    /// Read and verify all pack data.
    FullData,
}

// ---- Entry points ------------------------------------------------------------------------

fn backends(
    spec: &RepoSpec,
    ctx: &OpContext,
    policy: &CancelPolicy,
) -> EngineResult<(RepositoryBackends, Arc<GuardedBackend>)> {
    let raw = location::to_backend_options(&spec.backend)?
        .to_backends()
        .map_err(|e| EngineError::new(ErrorCategory::InvalidConfig, e.display_log()))?;
    let guarded = Arc::new(GuardedBackend::new(
        raw.repository(),
        ctx.clone(),
        policy.clone(),
    ));
    Ok((RepositoryBackends::new(guarded.clone(), None), guarded))
}

fn repo_options(spec: &RepoSpec) -> RepositoryOptions {
    let mut opts = RepositoryOptions::default();
    match &spec.cache_dir {
        Some(dir) => opts.cache_dir = Some(dir.clone()),
        None => opts.no_cache = true,
    }
    opts
}

fn new_repo(
    spec: &RepoSpec,
    ctx: &OpContext,
    policy: &CancelPolicy,
) -> EngineResult<(Repository<()>, Arc<GuardedBackend>)> {
    let (be, raw) = backends(spec, ctx, policy)?;
    let repo = Repository::new_with_progress(
        &repo_options(spec),
        &be,
        ProgressBridge(ctx.progress.clone()),
    )
    .map_err(|e| EngineError::from_rustic(&e, false))?;
    Ok((repo, raw))
}

/// Run `f`, mapping Rustic errors and containing panics (requires `panic = "unwind"`).
fn guarded<T>(ctx: &OpContext, f: impl FnOnce() -> RusticResult<T>) -> EngineResult<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(EngineError::from_rustic(&e, ctx.cancel.is_cancelled())),
        // Rustic's restore unwraps failed pack reads inside its thread pool; after a
        // cancellation those failures are our own refusals, not a broken engine.
        Err(_) if ctx.cancel.is_cancelled() => {
            Err(EngineError::new(ErrorCategory::Cancelled, "cancelled"))
        }
        Err(panic) => {
            let msg = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            Err(EngineError::new(
                ErrorCategory::Panicked,
                format!("engine panicked: {msg}"),
            ))
        }
    }
}

fn check_cancel(ctx: &OpContext) -> EngineResult<()> {
    if ctx.cancel.is_cancelled() {
        Err(EngineError::new(ErrorCategory::Cancelled, "cancelled"))
    } else {
        Ok(())
    }
}

/// Whether a repository config exists at the location. Needs no password, and therefore
/// cannot reveal the repository identity: the id lives inside the encrypted config file
/// (`config_id()` is only the storage id of that file). Use [`open`] + [`OpenRepo::info`].
pub fn probe(spec: &RepoSpec, ctx: &OpContext) -> EngineResult<bool> {
    let (repo, _) = new_repo(spec, ctx, &CancelPolicy::default())?;
    guarded(ctx, || repo.config_id()).map(|id| id.is_some())
}

/// Explicitly create a new repository. Never re-initializes an existing one.
pub fn init(spec: &RepoSpec, ctx: &OpContext) -> EngineResult<RepoInfo> {
    let (repo, _) = new_repo(spec, ctx, &CancelPolicy::default())?;
    if guarded(ctx, || repo.config_id())?.is_some() {
        return Err(EngineError::new(
            ErrorCategory::AlreadyInitialized,
            "a repository already exists at this location",
        ));
    }
    let creds = Credentials::password(spec.password.expose());
    let repo = guarded(ctx, || {
        repo.init(&creds, &KeyOptions::default(), &ConfigOptions::default())
    })?;
    Ok(info_of(&repo))
}

/// Open an existing repository for one operation.
pub fn open(spec: &RepoSpec, ctx: &OpContext) -> EngineResult<OpenRepo> {
    let cancel_policy = CancelPolicy::default();
    let (repo, backend) = new_repo(spec, ctx, &cancel_policy)?;
    if guarded(ctx, || repo.config_id())?.is_none() {
        return Err(EngineError::new(
            ErrorCategory::NotInitialized,
            "no repository exists at this location",
        ));
    }
    let creds = Credentials::password(spec.password.expose());
    let repo = guarded(ctx, || repo.open(&creds))?;
    Ok(OpenRepo {
        repo,
        backend,
        ctx: ctx.clone(),
        cancel_policy,
    })
}

fn info_of<S: rustic_core::Open>(repo: &Repository<S>) -> RepoInfo {
    let cfg = repo.config();
    RepoInfo {
        repository_id: cfg.id.to_hex().to_string(),
        format_version: cfg.version,
    }
}

fn snapshot_info(s: &SnapshotFile) -> SnapshotInfo {
    let tags: Vec<String> = s.tags.iter().cloned().collect();
    let find = |prefix: &str| {
        tags.iter()
            .find_map(|t| t.strip_prefix(prefix).map(str::to_string))
    };
    SnapshotInfo {
        id: s.id.to_hex().to_string(),
        time: s.time.timestamp(),
        hostname: s.hostname.clone(),
        paths: s.paths.iter().cloned().collect(),
        source_id: find(SOURCE_TAG_PREFIX),
        run_id: find(RUN_TAG_PREFIX),
        tags,
        item_errors: s.summary.as_ref().map(|x| x.error_count),
        summary: s.summary.as_ref().map(|x| SnapshotTotals {
            files: x.total_files_processed,
            dirs: x.total_dirs_processed,
            bytes: x.total_bytes_processed,
            backup_start: x.backup_start.timestamp(),
            backup_end: x.backup_end.timestamp(),
        }),
    }
}

fn sorted_snapshots<S: rustic_core::Open>(
    repo: &Repository<S>,
    ctx: &OpContext,
) -> EngineResult<Vec<SnapshotInfo>> {
    let mut snaps = guarded(ctx, || repo.get_all_snapshots())?;
    snaps.sort_by(|a, b| a.time.cmp(&b.time).then_with(|| a.id.cmp(&b.id)));
    Ok(snaps.iter().map(snapshot_info).collect())
}

/// Permission bits (`0o7777`) of a mode as stored in snapshots: Restic and Rustic store Go's
/// `fs.FileMode`, whose type, setuid, setgid and sticky flags live in the high bits.
pub fn unix_permissions(go_mode: u32) -> u32 {
    const SETUID: u32 = 1 << 23;
    const SETGID: u32 = 1 << 22;
    const STICKY: u32 = 1 << 20;
    let mut m = go_mode & 0o777;
    for (go, unix) in [(SETUID, 0o4000), (SETGID, 0o2000), (STICKY, 0o1000)] {
        if go_mode & go != 0 {
            m |= unix;
        }
    }
    m
}

/// Validate a snapshot-internal path: only normal components, no `..`, no NUL.
/// A leading `/` is accepted and ignored (snapshot paths are rooted at the snapshot tree).
pub fn snapshot_path_components(path: &Path) -> EngineResult<Vec<OsString>> {
    use std::os::unix::ffi::OsStrExt;
    if path.as_os_str().as_bytes().contains(&0) {
        return Err(EngineError::new(
            ErrorCategory::NotFound,
            "path contains NUL byte",
        ));
    }
    let mut out = Vec::new();
    for c in path.components() {
        match c {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(n) => out.push(n.to_os_string()),
            Component::ParentDir | Component::Prefix(_) => {
                return Err(EngineError::new(
                    ErrorCategory::NotFound,
                    "path traversal is not allowed",
                ));
            }
        }
    }
    Ok(out)
}

pub struct OpenRepo {
    repo: Repository<OpenStatus>,
    backend: Arc<GuardedBackend>,
    ctx: OpContext,
    cancel_policy: CancelPolicy,
}

impl OpenRepo {
    pub fn info(&self) -> RepoInfo {
        info_of(&self.repo)
    }

    /// All snapshots, oldest first.
    pub fn snapshots(&self) -> EngineResult<Vec<SnapshotInfo>> {
        sorted_snapshots(&self.repo, &self.ctx)
    }

    fn latest_for_source(&self, source_id: &str) -> EngineResult<Option<SnapshotFile>> {
        let tag = format!("{SOURCE_TAG_PREFIX}{source_id}");
        let snaps = guarded(&self.ctx, || self.repo.get_all_snapshots())?;
        Ok(snaps
            .into_iter()
            .filter(|s| s.tags.contains(&tag))
            .max_by(|a, b| a.time.cmp(&b.time)))
    }

    /// Back up local paths as one snapshot tagged with the stable source id.
    /// Consumes the handle: indexing for backup takes ownership of the repository.
    pub fn backup(self, req: &BackupRequest) -> EngineResult<BackupOutcome> {
        self.backup_with(req, |opts, paths| {
            LocalSource::new(
                opts.ignore_save_opts,
                &opts.excludes,
                &opts.ignore_filter_opts,
                paths,
            )
        })
    }

    /// Backup with an arbitrary source; used by tests to inject gated/panicking sources.
    pub(crate) fn backup_with<S, F>(
        self,
        req: &BackupRequest,
        make_source: F,
    ) -> EngineResult<BackupOutcome>
    where
        S: rustic_core::ReadSource + 'static,
        S::Open: Send,
        S::Iter: Send,
        F: FnOnce(&BackupOptions, &[PathBuf]) -> RusticResult<S>,
    {
        check_cancel(&self.ctx)?;
        if req.paths.is_empty() {
            return Err(EngineError::new(
                ErrorCategory::InvalidConfig,
                "no source paths",
            ));
        }
        if req.source_id.contains(',') || req.run_id.as_deref().is_some_and(|r| r.contains(',')) {
            return Err(EngineError::new(
                ErrorCategory::InvalidConfig,
                "ids must not contain ','",
            ));
        }
        let paths: Vec<PathBuf> = req
            .paths
            .iter()
            .map(|p| {
                std::fs::canonicalize(p).map_err(|e| {
                    EngineError::new(
                        ErrorCategory::InvalidConfig,
                        format!("source path {}: {e}", p.display()),
                    )
                })
            })
            .collect::<Result<_, _>>()?;

        // Parent selection by stable source tag, not by host/paths (PLAN.md §3).
        let parent = self.latest_for_source(&req.source_id)?;

        let mut tags = format!("{SOURCE_TAG_PREFIX}{}", req.source_id);
        if let Some(run) = &req.run_id {
            tags.push_str(&format!(",{RUN_TAG_PREFIX}{run}"));
        }
        let snap = guarded(&self.ctx, || {
            let mut o = SnapshotOptions::default().add_tags(&tags)?;
            o.host.clone_from(&req.hostname);
            o.to_snapshot()
        })?;

        let mut opts = BackupOptions::default();
        opts.excludes.globs = req.excludes.iter().map(|g| format!("!{g}")).collect();
        let mut group = SnapshotGroupCriterion::default();
        group.hostname = false;
        group.label = false;
        group.paths = false;
        group.tags = false;
        opts.parent_opts.group_by = Some(group);
        match &parent {
            Some(p) => opts.parent_opts.parents = vec![p.id.to_hex().to_string()],
            None => opts.parent_opts.force = true,
        }

        let ctx = &self.ctx.clone();
        // Cancelling stops the walk; what was already read still flushes into packs and
        // the index, so the next backup deduplicates against it. Only the snapshot write
        // is refused: a cancelled backup never commits a partial snapshot (ADR 0003).
        self.cancel_policy.keep_data();
        let repo = guarded(ctx, || self.repo.to_indexed_ids())?;
        let result = guarded(ctx, || {
            let src = CancellableSource {
                inner: make_source(&opts, &paths)?,
                cancel: ctx.cancel.clone(),
                progress: ctx.progress.clone(),
            };
            repo.archive(&opts, &src, snap, &paths)
        })?;

        let summary = result.summary.clone().unwrap_or_default();
        Ok(BackupOutcome {
            snapshot_id: result.id.to_hex().to_string(),
            item_errors: summary.error_count,
            files_new: summary.files_new,
            files_changed: summary.files_changed,
            files_unmodified: summary.files_unmodified,
            bytes_processed: summary.total_bytes_processed,
            bytes_added_packed: summary.data_added_packed,
            parent_snapshot_id: parent.map(|p| p.id.to_hex().to_string()),
        })
    }

    /// Retention preview for one source's snapshots only. Snapshots without the source tag
    /// (external/unmanaged, other sources) are never considered.
    pub fn forget_preview(
        &self,
        source_id: &str,
        retention: &Retention,
        now: Timestamp,
    ) -> EngineResult<Vec<ForgetDecision>> {
        let tag = format!("{SOURCE_TAG_PREFIX}{source_id}");
        let snaps: Vec<SnapshotFile> = guarded(&self.ctx, || self.repo.get_all_snapshots())?
            .into_iter()
            .filter(|s| s.tags.contains(&tag))
            .collect();
        let to_i32 = |v: Option<u32>| v.map(|n| i32::try_from(n).unwrap_or(i32::MAX));
        let mut keep = KeepOptions::default();
        keep.keep_last = to_i32(retention.last);
        keep.keep_hourly = to_i32(retention.hourly);
        keep.keep_daily = to_i32(retention.daily);
        keep.keep_weekly = to_i32(retention.weekly);
        keep.keep_monthly = to_i32(retention.monthly);
        keep.keep_yearly = to_i32(retention.yearly);
        let now = Zoned::new(now, jiff::tz::TimeZone::UTC);
        let decisions = guarded(&self.ctx, || keep.apply(snaps, &now))?;
        let out: Vec<ForgetDecision> = decisions
            .into_iter()
            .map(|d| ForgetDecision {
                snapshot_id: d.snapshot.id.to_hex().to_string(),
                time: d.snapshot.time.timestamp(),
                keep: d.keep,
                reasons: d.reasons,
            })
            .collect();
        if !out.is_empty() && out.iter().all(|d| !d.keep) {
            return Err(EngineError::new(
                ErrorCategory::InvalidConfig,
                "retention policy would remove every snapshot of this source",
            ));
        }
        Ok(out)
    }

    /// Remove snapshot files by full id. Callers pass ids from an approved preview.
    pub fn forget(&self, snapshot_ids: &[String]) -> EngineResult<()> {
        check_cancel(&self.ctx)?;
        let ids = guarded(&self.ctx, || {
            snapshot_ids
                .iter()
                .map(|s| s.parse())
                .collect::<RusticResult<Vec<_>>>()
        })?;
        guarded(&self.ctx, || self.repo.delete_snapshots(&ids))
    }

    fn prune_options(keep_delete: Duration) -> PruneOptions {
        let mut o = PruneOptions::default();
        o.instant_delete = false; // never instant delete (PLAN.md §5)
        o.keep_marked =
            Span::new().seconds(i64::try_from(keep_delete.as_secs()).unwrap_or(i64::MAX));
        o
    }

    /// Compute what prune would do. No writes.
    pub fn prune_preview(&self, keep_delete: Duration) -> EngineResult<PruneSummary> {
        let opts = Self::prune_options(keep_delete);
        let plan = guarded(&self.ctx, || self.repo.prune_plan(&opts))?;
        let s = &plan.stats;
        Ok(PruneSummary {
            packs_to_remove: s.packs.unused,
            packs_to_repack: s.packs.repack,
            packs_kept: s.packs.keep,
            packs_unreferenced: s.packs_unref,
            bytes_unreferenced: s.size_unref,
            bytes_unused: s.size_sum().unused,
            marked_packs_to_remove: s.packs_to_delete.remove,
            marked_packs_to_recover: s.packs_to_delete.recover,
        })
    }

    /// Recompute the plan against current state and execute it.
    pub fn prune(&self, keep_delete: Duration) -> EngineResult<PruneSummary> {
        check_cancel(&self.ctx)?;
        let summary = self.prune_preview(keep_delete)?;
        let opts = Self::prune_options(keep_delete);
        guarded(&self.ctx, || {
            let plan = self.repo.prune_plan(&opts)?;
            self.repo.prune(&opts, plan)
        })?;
        Ok(summary)
    }

    pub fn check(&self, depth: CheckDepth) -> EngineResult<()> {
        let mut opts = CheckOptions::default();
        opts.read_data = depth == CheckDepth::FullData;
        let results = guarded(&self.ctx, || self.repo.check(opts))?;
        guarded(&self.ctx, || results.is_ok())
    }

    /// Load the full index for browsing, file reads and restore.
    pub fn indexed(self) -> EngineResult<IndexedRepo> {
        // Listed before loading: if the index changes meanwhile, the fingerprint is stale
        // and the next freshness check reloads (never the other way round).
        let index_files = index_fingerprint(&self.backend, &self.ctx)?;
        let info = info_of(&self.repo);
        let repo = guarded(&self.ctx, || self.repo.to_indexed())?;
        Ok(IndexedRepo {
            repo,
            backend: self.backend,
            ctx: self.ctx,
            info,
            index_files,
        })
    }
}

fn index_fingerprint(be: &GuardedBackend, ctx: &OpContext) -> EngineResult<Vec<String>> {
    let mut ids: Vec<String> = guarded(ctx, || be.list_with_size(FileType::Index))?
        .into_iter()
        .map(|(id, _)| id.to_hex().to_string())
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

/// A repository with its full index loaded: browsing, file reads and restore.
///
/// Read methods take `&self` and may be called from several threads at once (Rustic's
/// indexed repository is `Sync`). A handle shared that way is created with a context
/// that is never cancelled; per-call cancellation is checked between chunks instead.
pub struct IndexedRepo {
    repo: Repository<IndexedFullStatus>,
    backend: Arc<GuardedBackend>,
    ctx: OpContext,
    info: RepoInfo,
    /// Index files present when the index was loaded.
    index_files: Vec<String>,
}

impl IndexedRepo {
    pub fn info(&self) -> RepoInfo {
        self.info.clone()
    }

    /// Whether the loaded index still matches the repository: true unless index files were
    /// added or removed since (a backup, forget or prune). One listing request; no data read.
    pub fn is_current(&self) -> EngineResult<bool> {
        Ok(index_fingerprint(&self.backend, &self.ctx)? == self.index_files)
    }

    /// All snapshots, oldest first (always read from the repository, never cached).
    pub fn snapshots(&self) -> EngineResult<Vec<SnapshotInfo>> {
        sorted_snapshots(&self.repo, &self.ctx)
    }

    /// One snapshot by full id.
    pub fn snapshot_info(&self, snapshot_id: &str) -> EngineResult<SnapshotInfo> {
        self.snapshot(snapshot_id).map(|s| snapshot_info(&s))
    }

    fn snapshot(&self, snapshot_id: &str) -> EngineResult<SnapshotFile> {
        if snapshot_id.len() != 64 || !snapshot_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(EngineError::new(
                ErrorCategory::NotFound,
                "snapshot id must be a full 64-character hex id",
            ));
        }
        guarded(&self.ctx, || {
            self.repo.get_snapshot_from_str(snapshot_id, |_| true)
        })
        .map_err(|e| match e.category {
            ErrorCategory::Backend => EngineError::new(ErrorCategory::NotFound, e.message),
            _ => e,
        })
    }

    /// Resolve a path inside a snapshot by walking trees, never touching the host filesystem.
    fn resolve(&self, snapshot_id: &str, path: &Path) -> EngineResult<Node> {
        let snap = self.snapshot(snapshot_id)?;
        let mut node = Node::new_node(
            std::ffi::OsStr::new(""),
            NodeType::Dir,
            rustic_core::repofile::Metadata::default(),
        );
        node.subtree = Some(snap.tree);
        for comp in snapshot_path_components(path)? {
            let Some(tree_id) = node.subtree else {
                return Err(EngineError::new(ErrorCategory::NotFound, "not a directory"));
            };
            let tree = guarded(&self.ctx, || self.repo.get_tree(&tree_id))?;
            node = tree
                .nodes
                .into_iter()
                .find(|n| n.name() == comp.as_os_str())
                .ok_or_else(|| EngineError::new(ErrorCategory::NotFound, "path not found"))?;
        }
        Ok(node)
    }

    /// Immediate children of a directory inside a snapshot, sorted by raw name bytes.
    pub fn list_dir(&self, snapshot_id: &str, path: &Path) -> EngineResult<Vec<DirEntry>> {
        use std::os::unix::ffi::OsStrExt;
        let node = self.resolve(snapshot_id, path)?;
        let Some(tree_id) = node.subtree else {
            return Err(EngineError::new(
                ErrorCategory::UnsupportedNode,
                "not a directory",
            ));
        };
        let tree = guarded(&self.ctx, || self.repo.get_tree(&tree_id))?;
        let mut out: Vec<DirEntry> = tree
            .nodes
            .iter()
            .map(|n| DirEntry {
                name: n.name().into_owned(),
                kind: match n.node_type {
                    NodeType::File => EntryKind::File,
                    NodeType::Dir => EntryKind::Dir,
                    NodeType::Symlink { .. } => EntryKind::Symlink,
                    _ => EntryKind::Other,
                },
                size: n.meta.size,
                mtime: n.meta.mtime,
                mode: n.meta.mode.map(unix_permissions),
                has_children: n.subtree.is_some(),
                link_target: match &n.node_type {
                    NodeType::Symlink { .. } => Some(n.node_type.to_link().as_os_str().to_owned()),
                    _ => None,
                },
            })
            .collect();
        out.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
        Ok(out)
    }

    /// Resolve a regular file inside a snapshot. Symlinks are not followed.
    pub fn file(&self, snapshot_id: &str, path: &Path) -> EngineResult<FileHandle> {
        let node = self.resolve(snapshot_id, path)?;
        if !matches!(node.node_type, NodeType::File) {
            return Err(EngineError::new(
                ErrorCategory::UnsupportedNode,
                "only regular files can be downloaded",
            ));
        }
        Ok(FileHandle {
            name: node.name().into_owned(),
            size: node.meta.size,
            mtime: node.meta.mtime,
            node,
        })
    }

    /// Stream a resolved file to `sink` in bounded chunks, stopping when `cancel` is set.
    /// Returns bytes written. Memory use is bounded by `chunk_size` plus Rustic's blob cache.
    pub fn stream_file(
        &self,
        file: &FileHandle,
        sink: &mut dyn Write,
        chunk_size: usize,
        cancel: &CancelToken,
    ) -> EngineResult<u64> {
        let size = file.size;
        let open = guarded(&self.ctx, || self.repo.open_file(&file.node))?;
        let chunk = chunk_size.max(4096) as u64;
        let mut offset = 0u64;
        while offset < size {
            if cancel.is_cancelled() || self.ctx.cancel.is_cancelled() {
                return Err(EngineError::new(ErrorCategory::Cancelled, "cancelled"));
            }
            let len = chunk.min(size - offset);
            let bytes = guarded(&self.ctx, || {
                self.repo.read_file_at(&open, offset as usize, len as usize)
            })?;
            if bytes.is_empty() {
                return Err(EngineError::new(
                    ErrorCategory::Backend,
                    "unexpected end of file data",
                ));
            }
            sink.write_all(&bytes)
                .map_err(|e| EngineError::new(ErrorCategory::Backend, format!("sink: {e}")))?;
            offset += bytes.len() as u64;
        }
        Ok(offset)
    }

    /// Stream a regular file to `sink` in bounded chunks. Symlinks are not followed.
    /// Returns bytes written.
    pub fn read_file(
        &self,
        snapshot_id: &str,
        path: &Path,
        sink: &mut dyn Write,
        chunk_size: usize,
    ) -> EngineResult<u64> {
        let file = self.file(snapshot_id, path)?;
        self.stream_file(&file, sink, chunk_size, &self.ctx.cancel.clone())
    }

    /// Restore `path` (file or directory) from a snapshot into `dest`.
    /// With `dry_run` nothing is written and the summary is a preview.
    pub fn restore(
        &self,
        snapshot_id: &str,
        path: &Path,
        dest: &Path,
        dry_run: bool,
    ) -> EngineResult<RestoreSummary> {
        check_cancel(&self.ctx)?;
        let node = self.resolve(snapshot_id, path)?;
        let dest_str = dest.to_str().ok_or_else(|| {
            EngineError::new(
                ErrorCategory::InvalidConfig,
                "restore destination must be UTF-8",
            )
        })?;
        let is_file = !node.is_dir();
        let mut ls = LsOptions::default();
        ls.recursive = true;
        let opts = RestoreOptions::default();
        let ctx = &self.ctx;
        let summary = guarded(ctx, || {
            let dest = LocalDestination::new(dest_str, !dry_run, is_file)?;
            let streamer = self.repo.ls(&node, &ls)?;
            let plan = self
                .repo
                .prepare_restore(&opts, streamer.clone(), &dest, dry_run)?;
            let summary = RestoreSummary {
                files_to_restore: plan.stats.files.restore,
                files_unchanged: plan.stats.files.unchanged,
                files_to_modify: plan.stats.files.modify,
                dirs_to_restore: plan.stats.dirs.restore,
                bytes_to_restore: plan.restore_size,
                bytes_matched: plan.matched_size,
                dry_run,
            };
            if !dry_run {
                self.repo.restore(plan, &opts, streamer, &dest)?;
            }
            Ok(summary)
        })?;
        Ok(summary)
    }
}

#[cfg(test)]
mod tests;
