//! Cancellation, progress and backend instrumentation shared by all engine operations.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use bytes::Bytes;
use rustic_core::{
    BytesList, FileType, Id, Progress, ProgressBars, ProgressType, ReadBackend, ReadSource,
    ReadSourceEntry, ReadSourceOpen, RusticError, RusticProgress, RusticResult, WriteBackend,
};

/// Cooperative cancellation flag. Cloning shares the flag.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Shared, lock-light progress state for one operation. The engine writes it from worker
/// threads; callers poll [`ProgressSnapshot`] at their own cadence (PLAN.md §6: persist
/// progress at throttled cadence). No callback runs on engine threads.
#[derive(Debug, Default)]
pub struct ProgressState {
    phase: Mutex<Phase>,
    done: AtomicU64,
    current_files: Mutex<Vec<Arc<Path>>>,
    /// Bytes actually written to the repository backend (physical, after dedup/compression).
    uploaded: AtomicU64,
    /// Per-item errors reported by Rustic (e.g. unreadable source file).
    item_errors: AtomicU64,
}

#[derive(Debug, Default)]
struct Phase {
    title: String,
    total: Option<u64>,
    backup: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressSnapshot {
    pub phase: String,
    pub total: u64,
    pub done: u64,
    pub uploaded_bytes: u64,
    pub item_errors: u64,
    pub backup: Option<BackupProgressSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupProgressSnapshot {
    pub bytes_total: Option<u64>,
    pub current_files: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ProgressHandle(Arc<ProgressState>);

impl ProgressHandle {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn snapshot(&self) -> ProgressSnapshot {
        let phase = self.0.phase.lock().unwrap_or_else(|e| e.into_inner());
        ProgressSnapshot {
            phase: phase.title.clone(),
            total: phase.total.unwrap_or_default(),
            done: self.0.done.load(Ordering::Relaxed),
            uploaded_bytes: self.0.uploaded.load(Ordering::Relaxed),
            item_errors: self.0.item_errors.load(Ordering::Relaxed),
            backup: phase.backup.then(|| BackupProgressSnapshot {
                bytes_total: phase.total,
                current_files: self
                    .0
                    .current_files
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .take(3)
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect(),
            }),
        }
    }
    pub(crate) fn add_uploaded(&self, n: u64) {
        self.0.uploaded.fetch_add(n, Ordering::Relaxed);
    }
}

/// Context passed to every engine operation.
#[derive(Debug, Clone, Default)]
pub struct OpContext {
    pub cancel: CancelToken,
    pub progress: ProgressHandle,
    /// Test-only fault injection: fail backend writes once this many bytes were written.
    #[doc(hidden)]
    pub fail_writes_after_bytes: Option<u64>,
    /// Test-only: request cancellation at the first data pack read (restore, file read).
    #[doc(hidden)]
    pub cancel_on_data_read: bool,
}

// ---- Rustic progress bridge -------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct ProgressBridge(pub ProgressHandle);

impl ProgressBars for ProgressBridge {
    fn progress(&self, tpe: ProgressType, prefix: &str) -> Progress {
        if let Ok(mut phase) = self.0.0.phase.lock() {
            *phase = Phase {
                title: prefix.to_owned(),
                total: None,
                // Rustic uses this byte progress bar for the archive and its parallel size scan.
                backup: matches!(tpe, ProgressType::Bytes) && prefix == "backing up...",
            };
            self.0.0.done.store(0, Ordering::Relaxed);
        }
        Progress::new(PhaseProgress(self.0.clone()))
    }
}

#[derive(Debug)]
struct PhaseProgress(ProgressHandle);

impl RusticProgress for PhaseProgress {
    fn is_hidden(&self) -> bool {
        // Not hidden: hidden progress makes Rustic skip the size scan during backup.
        false
    }
    fn set_length(&self, len: u64) {
        if let Ok(mut phase) = self.0.0.phase.lock() {
            phase.total = Some(len);
        }
    }
    fn set_title(&self, title: &str) {
        if let Ok(mut phase) = self.0.0.phase.lock() {
            phase.title.clear();
            phase.title.push_str(title);
        }
    }
    fn inc(&self, inc: u64) {
        self.0.0.done.fetch_add(inc, Ordering::Relaxed);
    }
    fn finish(&self) {}
    fn error(&self, _item: Option<&str>, _during: &str, _message: &str) {
        // Item paths are sensitive-ish; the count is what drives health (PLAN.md §8).
        self.0.0.item_errors.fetch_add(1, Ordering::Relaxed);
    }
}

// ---- Guarded backend --------------------------------------------------------------------

/// What [`GuardedBackend`] still allows once the operation is cancelled. Shared between the
/// backend and the [`super::OpenRepo`] that owns it; the operation selects it before starting.
#[derive(Debug, Clone, Default)]
pub(crate) struct CancelPolicy(Arc<AtomicBool>);

impl CancelPolicy {
    /// Backup: after cancellation keep flushing data packs, trees and index files so the
    /// uploaded data is reused by the next backup, but refuse the snapshot write (and any
    /// delete), so no partial snapshot is ever committed (ADR 0003).
    pub fn keep_data(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    fn keeps_data(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Wraps the raw repository backend to (1) enforce the [`CancelPolicy`] after cancellation:
/// by default every read, write and delete fails; for backup only the snapshot write and
/// deletes fail, so a cancelled backup never commits a snapshot, (2) count uploaded bytes and
/// (3) inject write faults in tests.
#[derive(Debug)]
pub(crate) struct GuardedBackend {
    pub inner: Arc<dyn WriteBackend>,
    pub ctx: OpContext,
    policy: CancelPolicy,
    written: AtomicU64,
}

impl GuardedBackend {
    pub fn new(inner: Arc<dyn WriteBackend>, ctx: OpContext, policy: CancelPolicy) -> Self {
        Self {
            inner,
            ctx,
            policy,
            written: AtomicU64::new(0),
        }
    }

    /// Whether cancellation blocks this access: everything by default; with `keep_data`
    /// only snapshot writes and deletes.
    fn blocked(&self, tpe: Option<FileType>, delete: bool) -> bool {
        self.ctx.cancel.is_cancelled()
            && (!self.policy.keeps_data() || delete || tpe == Some(FileType::Snapshot))
    }

    /// Reads also stop after cancellation so restore/check/download end promptly.
    fn check_read(&self) -> RusticResult<()> {
        if self.blocked(None, false) {
            return Err(RusticError::new(
                rustic_core::ErrorKind::Backend,
                "operation cancelled; refusing repository read",
            ));
        }
        Ok(())
    }

    fn check_write(&self, tpe: FileType, len: u64, delete: bool) -> RusticResult<()> {
        if self.blocked(Some(tpe), delete) {
            return Err(RusticError::new(
                rustic_core::ErrorKind::Backend,
                "operation cancelled; refusing repository write",
            ));
        }
        let total = self.written.fetch_add(len, Ordering::SeqCst) + len;
        if let Some(limit) = self.ctx.fail_writes_after_bytes
            && total > limit
        {
            return Err(RusticError::new(
                rustic_core::ErrorKind::Backend,
                "injected write failure (test)",
            ));
        }
        Ok(())
    }
}

impl ReadBackend for GuardedBackend {
    fn location(&self) -> String {
        self.inner.location()
    }
    fn list_with_size(&self, tpe: FileType) -> RusticResult<Vec<(Id, u32)>> {
        self.inner.list_with_size(tpe)
    }
    fn read_full(&self, tpe: FileType, id: &Id) -> RusticResult<Bytes> {
        self.check_read()?;
        self.inner.read_full(tpe, id)
    }
    fn read_partial(
        &self,
        tpe: FileType,
        id: &Id,
        cacheable: bool,
        offset: u32,
        length: u32,
    ) -> RusticResult<Bytes> {
        // Tree packs are read cacheable, data packs not.
        if self.ctx.cancel_on_data_read && tpe == FileType::Pack && !cacheable {
            self.ctx.cancel.cancel();
        }
        self.check_read()?;
        self.inner.read_partial(tpe, id, cacheable, offset, length)
    }
    fn warmup_path(&self, tpe: FileType, id: &Id) -> String {
        self.inner.warmup_path(tpe, id)
    }
    fn needs_warm_up(&self) -> bool {
        self.inner.needs_warm_up()
    }
    fn warm_up(&self, tpe: FileType, id: &Id) -> RusticResult<()> {
        self.inner.warm_up(tpe, id)
    }
}

impl WriteBackend for GuardedBackend {
    fn create(&self) -> RusticResult<()> {
        self.check_write(FileType::Config, 0, false)?;
        self.inner.create()
    }
    fn write_bytes(
        &self,
        tpe: FileType,
        id: &Id,
        cacheable: bool,
        content: BytesList,
    ) -> RusticResult<()> {
        let len = content.size() as u64;
        self.check_write(tpe, len, false)?;
        self.inner.write_bytes(tpe, id, cacheable, content)?;
        self.ctx.progress.add_uploaded(len);
        Ok(())
    }
    fn remove(&self, tpe: FileType, id: &Id, cacheable: bool) -> RusticResult<()> {
        self.check_write(tpe, 0, true)?;
        self.inner.remove(tpe, id, cacheable)
    }
}

// ---- Cancellable source -----------------------------------------------------------------

/// Wraps a [`ReadSource`] so a cancelled backup stops walking and reading promptly.
///
/// Rustic's archiver treats source errors as per-item errors (counted, not fatal) and
/// still commits a snapshot when the iterator ends. Ending iteration early is therefore
/// only safe together with [`GuardedBackend`] under [`CancelPolicy::keep_data`]: data and
/// index still flush, the final snapshot write fails.
pub(crate) struct CancellableSource<S> {
    pub inner: S,
    pub cancel: CancelToken,
    pub progress: ProgressHandle,
}

pub(crate) struct CancellableIter<I> {
    inner: I,
    cancel: CancelToken,
    progress: ProgressHandle,
}

impl<I, O> Iterator for CancellableIter<I>
where
    I: Iterator<Item = RusticResult<ReadSourceEntry<O>>>,
{
    type Item = RusticResult<ReadSourceEntry<CancellableOpen<O>>>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.cancel.is_cancelled() {
            return None;
        }
        self.inner.next().map(|r| {
            r.map(|e| {
                let open = e.open.map(|o| CancellableOpen {
                    inner: o,
                    cancel: self.cancel.clone(),
                    progress: self.progress.clone(),
                    path: Arc::from(e.path.as_path()),
                });
                ReadSourceEntry {
                    path: e.path,
                    node: e.node,
                    open,
                }
            })
        })
    }
}

pub(crate) struct CancellableOpen<O> {
    inner: O,
    cancel: CancelToken,
    progress: ProgressHandle,
    path: Arc<Path>,
}

impl<O: ReadSourceOpen> ReadSourceOpen for CancellableOpen<O> {
    type Reader = CancellableReader<O::Reader>;
    fn open(self) -> RusticResult<Self::Reader> {
        let inner = self.inner.open()?;
        self.progress
            .0
            .current_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(self.path.clone());
        Ok(CancellableReader {
            inner,
            cancel: self.cancel,
            progress: self.progress,
            path: self.path,
        })
    }
}

pub(crate) struct CancellableReader<R> {
    inner: R,
    cancel: CancelToken,
    progress: ProgressHandle,
    path: Arc<Path>,
}

impl<R> Drop for CancellableReader<R> {
    fn drop(&mut self) {
        let mut files = self
            .progress
            .0
            .current_files
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(index) = files.iter().position(|p| Arc::ptr_eq(p, &self.path)) {
            files.swap_remove(index);
        }
    }
}

impl<R: Read> Read for CancellableReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.is_cancelled() {
            // Not `Interrupted`: std read loops retry that kind forever.
            return Err(std::io::Error::other("operation cancelled"));
        }
        self.inner.read(buf)
    }
}

impl<S> ReadSource for CancellableSource<S>
where
    S: ReadSource,
    S::Open: Send,
{
    type Open = CancellableOpen<S::Open>;
    type Iter = CancellableIter<S::Iter>;

    fn size(&self) -> RusticResult<Option<u64>> {
        self.inner.size()
    }
    fn entries(&self) -> Self::Iter {
        CancellableIter {
            inner: self.inner.entries(),
            cancel: self.cancel.clone(),
            progress: self.progress.clone(),
        }
    }
}
