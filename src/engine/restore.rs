//! Restore into a local directory with containment checks (PLAN.md §7).
//!
//! Rustic's `LocalDestination` already refuses `..`/absolute components, but it follows
//! symlinks that exist in the destination, and accepts trees with duplicate names (a symlink
//! `x` next to a directory `x`), which would let a crafted snapshot write outside the target.
//! Before anything is written every entry is therefore validated (safe names, no duplicates)
//! and compared with what already exists in the target (no symlinks or type mismatches on the
//! way). Special files (devices, FIFOs, sockets) are skipped and counted.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind as IoKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use rustic_core::repofile::{Node, NodeType};
use rustic_core::{LocalDestination, LsOptions, RestoreOptions, RusticResult};

use super::{EngineError, EngineResult, ErrorCategory, IndexedRepo, guarded};

/// What to do when the target already holds data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictPolicy {
    /// The target must not exist or be an empty directory.
    Fail,
    /// Restore over existing files with the same path (unrelated files are kept). Refused if
    /// a symlink or an entry of a different type is in the way.
    Overwrite,
}

/// Result of validating a restore against the snapshot and the target. No writes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreInspection {
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    /// Devices, FIFOs and sockets: never restored.
    pub special_skipped: u64,
    /// Logical bytes of the files.
    pub bytes: u64,
    pub target_exists: bool,
    /// The target exists and has entries.
    pub target_nonempty: bool,
    /// Entries already present at their restore path with the same type.
    pub existing: u64,
    /// Existing symlinks at or above a restore path (restoring would follow them).
    pub symlink_conflicts: u64,
    /// Existing entries of another type (e.g. a file where the snapshot has a directory).
    pub type_conflicts: u64,
}

impl RestoreInspection {
    /// Why the restore cannot proceed under `policy`, if it cannot.
    pub fn refusal(&self, policy: ConflictPolicy) -> Option<String> {
        match policy {
            ConflictPolicy::Fail if self.target_nonempty => Some(
                "the target directory is not empty; choose a new target or allow overwriting"
                    .into(),
            ),
            _ if self.symlink_conflicts > 0 => Some(format!(
                "{} existing symlink(s) in the target are in the way; remove them first",
                self.symlink_conflicts
            )),
            _ if self.type_conflicts > 0 => Some(format!(
                "{} existing entr(y/ies) in the target have a different type than in the snapshot",
                self.type_conflicts
            )),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreDone {
    pub inspection: RestoreInspection,
    /// Files written (new or changed).
    pub files_restored: u64,
    /// Existing files that already matched and were left alone.
    pub files_unchanged: u64,
    pub dirs_created: u64,
    /// Bytes read from the repository and written.
    pub bytes_restored: u64,
}

/// A snapshot path validated and split into components.
struct Selection {
    comps: Vec<OsString>,
    /// Number of leading components restored through a Rustic destination root: the
    /// destination path must be UTF-8 (`LocalDestination::new` takes `&str`), and a file is
    /// restored through its parent directory.
    root_len: usize,
    node: Node,
    ls: LsOptions,
}

impl Selection {
    /// Path of the selection relative to the Rustic destination root.
    fn suffix(&self) -> PathBuf {
        self.comps[self.root_len..].iter().collect()
    }
    fn root_rel(&self) -> PathBuf {
        self.comps[..self.root_len].iter().collect()
    }
}

/// Devices, FIFOs and sockets: never restored. (Rustic's `is_special` also covers symlinks,
/// which are restored.)
fn is_device_like(node: &Node) -> bool {
    matches!(
        node.node_type,
        NodeType::Dev { .. } | NodeType::Chardev { .. } | NodeType::Fifo | NodeType::Socket
    )
}

fn unsafe_snapshot(msg: impl Into<String>) -> EngineError {
    EngineError::new(ErrorCategory::UnsafeSnapshot, msg)
}

/// A node name must be one normal path component.
fn check_name(name: &OsStr) -> EngineResult<()> {
    let b = name.as_bytes();
    if b.is_empty() || b == b"." || b == b".." || b.contains(&b'/') || b.contains(&0) {
        return Err(unsafe_snapshot(format!(
            "the snapshot contains an unsafe file name {:?}",
            name.to_string_lossy()
        )));
    }
    Ok(())
}

/// Detects duplicate names within one directory of a depth-first node stream.
#[derive(Default)]
struct DuplicateGuard {
    stack: Vec<(PathBuf, HashSet<OsString>)>,
}

impl DuplicateGuard {
    fn check(&mut self, path: &Path, name: &OsStr) -> EngineResult<()> {
        let parent = path.parent().unwrap_or(Path::new(""));
        while let Some((top, _)) = self.stack.last() {
            if top == parent || parent.starts_with(top) {
                break;
            }
            self.stack.pop();
        }
        if self.stack.last().is_none_or(|(top, _)| top != parent) {
            self.stack.push((parent.to_path_buf(), HashSet::new()));
        }
        let (_, names) = self.stack.last_mut().expect("pushed above");
        if !names.insert(name.to_os_string()) {
            return Err(unsafe_snapshot(format!(
                "the snapshot lists {:?} twice in one directory",
                name.to_string_lossy()
            )));
        }
        Ok(())
    }
}

/// How `path` exists on disk, without following symlinks.
enum OnDisk {
    Missing,
    Dir,
    File,
    Symlink,
    Other,
}

fn on_disk(path: &Path) -> EngineResult<OnDisk> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Ok(OnDisk::Symlink),
        Ok(m) if m.is_dir() => Ok(OnDisk::Dir),
        Ok(m) if m.is_file() => Ok(OnDisk::File),
        Ok(_) => Ok(OnDisk::Other),
        Err(e) if e.kind() == IoKind::NotFound => Ok(OnDisk::Missing),
        Err(e) => Err(io_error(path, e)),
    }
}

fn io_error(path: &Path, e: std::io::Error) -> EngineError {
    EngineError::new(
        ErrorCategory::Destination,
        format!("{}: {e}", path.display()),
    )
}

/// Creates `base/rel` one component at a time (mode 0700 for new directories), refusing to
/// pass through symlinks or non-directories. `base` must exist.
pub fn create_dirs_nofollow(base: &Path, rel: &Path) -> EngineResult<()> {
    let mut cur = base.to_path_buf();
    for c in rel.components() {
        cur.push(c);
        match on_disk(&cur)? {
            OnDisk::Dir => {}
            OnDisk::Missing => match fs::DirBuilder::new().mode(0o700).create(&cur) {
                Ok(()) => {}
                // Raced with another creator: re-check what is there now.
                Err(e) if e.kind() == IoKind::AlreadyExists => {
                    if !matches!(on_disk(&cur)?, OnDisk::Dir) {
                        return Err(EngineError::new(
                            ErrorCategory::Conflict,
                            format!("{} is not a directory", cur.display()),
                        ));
                    }
                }
                Err(e) => return Err(io_error(&cur, e)),
            },
            _ => {
                return Err(EngineError::new(
                    ErrorCategory::Conflict,
                    format!("{} is a symlink or not a directory", cur.display()),
                ));
            }
        }
    }
    Ok(())
}

impl IndexedRepo {
    fn selections(&self, snapshot_id: &str, paths: &[PathBuf]) -> EngineResult<Vec<Selection>> {
        let mut out: Vec<Selection> = Vec::with_capacity(paths.len());
        for p in paths {
            let comps = super::snapshot_path_components(p)?;
            let node = self.resolve(snapshot_id, p)?;
            if is_device_like(&node) {
                return Err(EngineError::new(
                    ErrorCategory::UnsupportedNode,
                    "special files (devices, FIFOs, sockets) cannot be restored",
                ));
            }
            let utf8 = comps.iter().take_while(|c| c.to_str().is_some()).count();
            let root_len = if node.is_dir() {
                utf8
            } else {
                utf8.min(comps.len().saturating_sub(1))
            };
            let (node, recursive) = if root_len == comps.len() {
                (node, true)
            } else {
                let parent: PathBuf = comps[..root_len].iter().collect();
                let recursive = node.is_dir() || root_len + 1 < comps.len();
                (self.resolve(snapshot_id, &parent)?, recursive)
            };
            let mut ls = LsOptions::default();
            ls.recursive = recursive;
            out.push(Selection {
                comps,
                root_len,
                node,
                ls,
            });
        }
        for (i, a) in out.iter().enumerate() {
            for b in &out[i + 1..] {
                let (pa, pb): (PathBuf, PathBuf) =
                    (a.comps.iter().collect(), b.comps.iter().collect());
                if pa.starts_with(&pb) || pb.starts_with(&pa) {
                    return Err(EngineError::new(
                        ErrorCategory::InvalidConfig,
                        "selected paths overlap; select each path once",
                    ));
                }
            }
        }
        Ok(out)
    }

    /// Nodes of a selection relative to its destination root: validated, special files
    /// dropped (and counted through `skipped`).
    fn selection_nodes<'a>(
        &'a self,
        sel: &'a Selection,
    ) -> EngineResult<impl Iterator<Item = RusticResult<(PathBuf, Node)>> + Clone + 'a> {
        let suffix = sel.suffix();
        let all = sel.root_len == sel.comps.len();
        let stream = guarded(&self.ctx, || self.repo.ls(&sel.node, &sel.ls))?;
        Ok(stream.filter(move |r| match r {
            Ok((p, n)) => (all || p.starts_with(&suffix)) && !is_device_like(n),
            Err(_) => true,
        }))
    }

    /// Validates the selected paths of a snapshot against `target` without writing.
    pub fn inspect_restore(
        &self,
        snapshot_id: &str,
        paths: &[PathBuf],
        target: &Path,
    ) -> EngineResult<RestoreInspection> {
        let sels = self.selections(snapshot_id, paths)?;
        self.inspect(&sels, target)
    }

    fn inspect(&self, sels: &[Selection], target: &Path) -> EngineResult<RestoreInspection> {
        let mut out = RestoreInspection::default();
        match on_disk(target)? {
            OnDisk::Missing => {}
            OnDisk::Dir => {
                out.target_exists = true;
                out.target_nonempty = fs::read_dir(target)
                    .map_err(|e| io_error(target, e))?
                    .next()
                    .is_some();
            }
            _ => {
                return Err(EngineError::new(
                    ErrorCategory::Conflict,
                    "the restore target exists and is not a directory",
                ));
            }
        }
        let check_disk = out.target_nonempty;
        for sel in sels {
            let root = target.join(sel.root_rel());
            if check_disk {
                // Directories above the selection (not part of the node stream).
                let mut cur = target.to_path_buf();
                for c in &sel.comps[..sel.comps.len().saturating_sub(1)] {
                    cur.push(c);
                    match on_disk(&cur)? {
                        OnDisk::Missing => break,
                        OnDisk::Dir => {}
                        OnDisk::Symlink => out.symlink_conflicts += 1,
                        _ => out.type_conflicts += 1,
                    }
                }
            }
            let mut dups = DuplicateGuard::default();
            let suffix = sel.suffix();
            let all = sel.root_len == sel.comps.len();
            let stream = guarded(&self.ctx, || self.repo.ls(&sel.node, &sel.ls))?;
            for item in stream {
                super::check_cancel(&self.ctx)?;
                let (path, node) = guarded(&self.ctx, || item)?;
                let name = node.name();
                check_name(&name)?;
                dups.check(&path, &name)?;
                if !all && !path.starts_with(&suffix) {
                    continue;
                }
                match node.node_type {
                    NodeType::Dir => out.dirs += 1,
                    NodeType::File => {
                        out.files += 1;
                        out.bytes += node.meta.size;
                    }
                    NodeType::Symlink { .. } => out.symlinks += 1,
                    _ => {
                        out.special_skipped += 1;
                        continue;
                    }
                }
                if check_disk {
                    match (on_disk(&root.join(&path))?, &node.node_type) {
                        (OnDisk::Missing, _) => {}
                        (OnDisk::Dir, NodeType::Dir) | (OnDisk::File, NodeType::File) => {
                            out.existing += 1;
                        }
                        (OnDisk::Symlink, _) => out.symlink_conflicts += 1,
                        _ => out.type_conflicts += 1,
                    }
                }
            }
        }
        Ok(out)
    }

    /// Restores the selected paths of a snapshot into `target`, keeping their full snapshot
    /// paths below it (`/data/x` → `<target>/data/x`). `target`'s parent must exist; the
    /// target is created (0700) if missing. Refuses unsafe snapshots and conflicts under
    /// `policy` before writing anything. A failure part-way leaves partial output behind.
    pub fn restore_into(
        &self,
        snapshot_id: &str,
        paths: &[PathBuf],
        target: &Path,
        policy: ConflictPolicy,
    ) -> EngineResult<RestoreDone> {
        super::check_cancel(&self.ctx)?;
        let sels = self.selections(snapshot_id, paths)?;
        let inspection = self.inspect(&sels, target)?;
        if let Some(why) = inspection.refusal(policy) {
            return Err(EngineError::new(ErrorCategory::Conflict, why));
        }
        let parent = target.parent().unwrap_or(Path::new("/"));
        let name = target.file_name().ok_or_else(|| {
            EngineError::new(ErrorCategory::InvalidConfig, "invalid restore target")
        })?;
        create_dirs_nofollow(parent, Path::new(name))?;
        let mut done = RestoreDone {
            inspection,
            ..Default::default()
        };
        let opts = RestoreOptions::default();
        for sel in &sels {
            super::check_cancel(&self.ctx)?;
            // Directories above the stream's first entries are created here: the selected
            // directory itself when it is the destination root, else its parents.
            let upto = if sel.root_len == sel.comps.len() {
                sel.comps.len()
            } else {
                sel.comps.len() - 1
            };
            let dirs: PathBuf = sel.comps[..upto].iter().collect();
            create_dirs_nofollow(target, &dirs)?;
            let root = target.join(sel.root_rel());
            let root_str = root.to_str().ok_or_else(|| {
                EngineError::new(
                    ErrorCategory::InvalidConfig,
                    "restore target path must be UTF-8",
                )
            })?;
            let nodes = self.selection_nodes(sel)?;
            let plan = guarded(&self.ctx, || {
                let dest = LocalDestination::new(root_str, false, false)?;
                let plan = self
                    .repo
                    .prepare_restore(&opts, nodes.clone(), &dest, false)?;
                Ok((dest, plan))
            })?;
            let (dest, plan) = plan;
            done.files_restored += plan.stats.files.restore + plan.stats.files.modify;
            done.files_unchanged += plan.stats.files.unchanged + plan.stats.files.verified;
            done.dirs_created += plan.stats.dirs.restore;
            done.bytes_restored += plan.restore_size;
            guarded(&self.ctx, || self.repo.restore(plan, &opts, nodes, &dest))?;
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_modes_map_to_unix_permissions() {
        use super::super::unix_permissions;
        assert_eq!(unix_permissions(0o644), 0o644);
        assert_eq!(unix_permissions(2_147_484_141), 0o755, "directory 0755");
        assert_eq!(unix_permissions(134_218_239), 0o777, "symlink 0777");
        assert_eq!(
            unix_permissions((1 << 31) | (1 << 20) | 0o777),
            0o1777,
            "/tmp"
        );
        assert_eq!(unix_permissions((1 << 23) | 0o755), 0o4755, "setuid");
    }

    #[test]
    fn names_must_be_single_components() {
        for bad in ["", ".", "..", "a/b", "/", "a\0b"] {
            assert!(check_name(OsStr::new(bad)).is_err(), "{bad:?}");
        }
        assert!(check_name(OsStr::from_bytes(b"ok-\xff")).is_ok());
    }

    #[test]
    fn duplicates_within_a_directory_are_detected() {
        let mut g = DuplicateGuard::default();
        for p in ["a", "a/x", "a/y", "b", "b/x", "c"] {
            let p = Path::new(p);
            g.check(p, p.file_name().unwrap()).unwrap();
        }
        // `a` again at the top level, after descending elsewhere.
        assert!(g.check(Path::new("a"), OsStr::new("a")).is_err());
        let mut g = DuplicateGuard::default();
        g.check(Path::new("d/x"), OsStr::new("x")).unwrap();
        g.check(Path::new("d/x/in"), OsStr::new("in")).unwrap();
        assert!(g.check(Path::new("d/x"), OsStr::new("x")).is_err());
    }

    #[test]
    fn directory_creation_does_not_follow_symlinks() {
        let t = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        create_dirs_nofollow(t.path(), Path::new("a/b")).unwrap();
        assert!(t.path().join("a/b").is_dir());
        std::os::unix::fs::symlink(outside.path(), t.path().join("a/link")).unwrap();
        let e = create_dirs_nofollow(t.path(), Path::new("a/link/c")).unwrap_err();
        assert_eq!(e.category, ErrorCategory::Conflict);
        assert!(!outside.path().join("c").exists());
        std::fs::write(t.path().join("file"), b"").unwrap();
        assert!(create_dirs_nofollow(t.path(), Path::new("file/x")).is_err());
    }
}
