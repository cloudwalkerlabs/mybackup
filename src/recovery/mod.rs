//! Recovery: snapshot path tokens, restore targets and the shared read handle cache
//! (PLAN.md §7).

pub mod cache;

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Longest accepted snapshot path, in bytes.
const MAX_PATH_BYTES: usize = 4096;

/// A path inside a snapshot. `token` is lossless (also for names that are not UTF-8);
/// `path` is for display and is exact only when `utf8` is true.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SnapshotPath {
    /// Absolute path inside the snapshot, invalid UTF-8 replaced by U+FFFD.
    pub path: String,
    /// Opaque lossless path token: pass it back as `token` to address this entry.
    pub token: String,
    /// `path` is exact (the raw path is valid UTF-8).
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub utf8: bool,
}

fn yes() -> bool {
    true
}
fn is_true(b: &bool) -> bool {
    *b
}

impl SnapshotPath {
    pub fn new(raw: &Path) -> Self {
        Self {
            path: raw.to_string_lossy().into_owned(),
            token: encode_token(raw),
            utf8: raw.to_str().is_some(),
        }
    }

    pub fn raw(&self) -> Result<PathBuf, String> {
        decode_token(&self.token)
    }
}

/// Lossless token for a snapshot path: URL-safe base64 of the raw bytes.
pub fn encode_token(raw: &Path) -> String {
    URL_SAFE_NO_PAD.encode(raw.as_os_str().as_bytes())
}

/// Decodes and validates a token (see [`normalize`]).
pub fn decode_token(token: &str) -> Result<PathBuf, String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(token.trim_end_matches('='))
        .map_err(|_| "invalid path token".to_string())?;
    normalize(Path::new(&OsString::from_vec(bytes)))
}

/// Validates a path inside a snapshot and returns it absolute and normalized: only normal
/// components (no `..`, no `.`), no NUL bytes, bounded length. Never touches the host.
pub fn normalize(p: &Path) -> Result<PathBuf, String> {
    let bytes = p.as_os_str().as_bytes();
    if bytes.contains(&0) {
        return Err("path must not contain NUL bytes".into());
    }
    if bytes.len() > MAX_PATH_BYTES {
        return Err(format!("path is longer than {MAX_PATH_BYTES} bytes"));
    }
    let mut out = PathBuf::from("/");
    for c in p.components() {
        match c {
            Component::RootDir => {}
            Component::Normal(n) => out.push(n),
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err("path must not contain \".\" or \"..\" components".into());
            }
        }
    }
    // `Path::components` silently drops interior `.`; reject it explicitly.
    if bytes.split(|b| *b == b'/').any(|c| c == b"." || c == b"..") {
        return Err("path must not contain \".\" or \"..\" components".into());
    }
    Ok(out)
}

/// Exactly one of a display path and a token.
pub fn parse_path(path: Option<&str>, token: Option<&str>) -> Result<PathBuf, String> {
    match (path, token) {
        (Some(_), Some(_)) => Err("give either `path` or `token`, not both".into()),
        (Some(p), None) => normalize(Path::new(p)),
        (None, Some(t)) => decode_token(t),
        (None, None) => Ok(PathBuf::from("/")),
    }
}

/// How a restore treats existing data in its target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConflictMode {
    /// The target must not exist or be an empty directory (default).
    #[default]
    Fail,
    /// Overwrite files with the same paths; unrelated files are kept. Refused when symlinks
    /// or entries of another type are in the way.
    Overwrite,
}

impl From<ConflictMode> for crate::engine::ConflictPolicy {
    fn from(m: ConflictMode) -> Self {
        match m {
            ConflictMode::Fail => Self::Fail,
            ConflictMode::Overwrite => Self::Overwrite,
        }
    }
}

/// Resolves a restore target below `root`. `rel` must be a relative path of normal UTF-8
/// components; without one a new directory name is generated.
pub fn resolve_target(
    root: &Path,
    rel: Option<&str>,
    snapshot_id: &str,
    now: jiff::Timestamp,
) -> Result<PathBuf, String> {
    let rel = match rel {
        Some(r) => r.to_string(),
        None => format!(
            "restore-{}-{}",
            now.strftime("%Y%m%dT%H%M%SZ"),
            &snapshot_id[..snapshot_id.len().min(8)]
        ),
    };
    let p = Path::new(&rel);
    if rel.is_empty() || p.is_absolute() {
        return Err("must be a relative path below the restore root".into());
    }
    if rel.len() > 1024 || rel.contains('\0') {
        return Err("invalid path".into());
    }
    if rel
        .split('/')
        .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return Err("must not contain empty, \".\" or \"..\" components".into());
    }
    Ok(root.join(p))
}

/// Whether `target` is strictly below `root` (lexically; both normalized).
pub fn is_below(root: &Path, target: &Path) -> bool {
    target != root && target.starts_with(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_round_trip_non_utf8() {
        let raw = Path::new(std::ffi::OsStr::from_bytes(b"/data/non-utf8-\xff\xfe.txt"));
        let sp = SnapshotPath::new(raw);
        assert!(!sp.utf8);
        assert_eq!(sp.path, "/data/non-utf8-\u{fffd}\u{fffd}.txt");
        assert_eq!(sp.raw().unwrap(), raw);
        assert!(SnapshotPath::new(Path::new("/a/b")).utf8);
    }

    #[test]
    fn malicious_paths_are_rejected() {
        for bad in ["/a/../b", "..", "/a/./b", "a/..", "/x\0y"] {
            assert!(normalize(Path::new(bad)).is_err(), "{bad:?}");
            assert!(
                decode_token(&encode_token(Path::new(bad))).is_err(),
                "{bad:?}"
            );
        }
        assert!(decode_token("not base64!").is_err());
        assert_eq!(normalize(Path::new("a//b/")).unwrap(), Path::new("/a/b"));
        assert_eq!(normalize(Path::new("/")).unwrap(), Path::new("/"));
        assert!(parse_path(Some("/a"), Some("Lw")).is_err());
        assert_eq!(parse_path(None, None).unwrap(), Path::new("/"));
    }

    #[test]
    fn restore_targets_stay_below_the_root() {
        let root = Path::new("/restore");
        let now: jiff::Timestamp = "2026-12-05T01:02:03Z".parse().unwrap();
        let id = "ab".repeat(32);
        assert_eq!(
            resolve_target(root, None, &id, now).unwrap(),
            Path::new("/restore/restore-20261205T010203Z-abababab")
        );
        assert_eq!(
            resolve_target(root, Some("x/y"), &id, now).unwrap(),
            Path::new("/restore/x/y")
        );
        for bad in ["", "/etc", "../x", "x/../../y", "x//y", "./x", "x/."] {
            assert!(
                resolve_target(root, Some(bad), &id, now).is_err(),
                "{bad:?}"
            );
        }
        assert!(is_below(root, Path::new("/restore/x")));
        assert!(!is_below(root, root));
        assert!(!is_below(root, Path::new("/restorex")));
    }
}
