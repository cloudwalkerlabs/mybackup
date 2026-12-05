//! Resolution of secret references (files, environment variables) to values.
//!
//! Values are only ever held in [`Secret`], whose `Debug` is redacted.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;
use utoipa::ToSchema;

use crate::domain::{self, BackendKind, Repository, SecretRef};
pub use crate::engine::Secret;
use crate::engine::{BackendSpec, RepoSpec, RestAuth};

/// Secrets larger than this are rejected (a misconfigured path, not a password).
const MAX_SECRET_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum SecretStatus {
    #[error("secret is available")]
    Ok,
    #[error("no secret reference is configured")]
    Unset,
    #[error("secret file or environment variable does not exist")]
    Missing,
    #[error("secret cannot be read")]
    Unreadable,
    #[error("secret is empty")]
    Empty,
}

/// Reads a secret file: at most 64 KiB, trailing CR/LF removed, must be non-empty UTF-8.
pub fn read_secret_file(path: &Path) -> Result<Secret, SecretStatus> {
    let f = std::fs::File::open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => SecretStatus::Missing,
        _ => SecretStatus::Unreadable,
    })?;
    let mut buf = Vec::new();
    f.take(MAX_SECRET_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|_| SecretStatus::Unreadable)?;
    if buf.len() as u64 > MAX_SECRET_BYTES {
        return Err(SecretStatus::Unreadable);
    }
    let s = String::from_utf8(buf).map_err(|_| SecretStatus::Unreadable)?;
    let s = s.trim_end_matches(['\n', '\r']);
    if s.is_empty() {
        return Err(SecretStatus::Empty);
    }
    Ok(Secret::new(s))
}

pub fn resolve(r: &SecretRef) -> Result<Secret, SecretStatus> {
    match (&r.file, &r.env) {
        (Some(f), None) => read_secret_file(f),
        (None, Some(e)) => match std::env::var(e) {
            Ok(v) if v.is_empty() => Err(SecretStatus::Empty),
            Ok(v) => Ok(Secret::new(v)),
            Err(std::env::VarError::NotPresent) => Err(SecretStatus::Missing),
            Err(std::env::VarError::NotUnicode(_)) => Err(SecretStatus::Unreadable),
        },
        _ => Err(SecretStatus::Unset),
    }
}

/// Whether a reference currently resolves, without returning the value.
pub fn status(r: &SecretRef) -> SecretStatus {
    match resolve(r) {
        Ok(_) => SecretStatus::Ok,
        Err(s) => s,
    }
}

/// Builds the engine's repository description, resolving secret references.
/// On failure returns the offending field and why.
pub fn repo_spec(
    r: &Repository,
    cache_dir: Option<PathBuf>,
) -> Result<RepoSpec, (&'static str, SecretStatus)> {
    let password = resolve(&r.password).map_err(|s| ("password", s))?;
    let backend = match (r.backend, &r.s3) {
        (BackendKind::Local, _) => BackendSpec::Local {
            path: PathBuf::from(&r.location),
        },
        (BackendKind::S3, Some(s3)) => {
            let (bucket, prefix) = domain::parse_s3_location(&r.location)
                .map_err(|_| ("location", SecretStatus::Unset))?;
            BackendSpec::S3 {
                endpoint: s3.endpoint.clone(),
                bucket,
                root: format!("/{prefix}"),
                region: s3.region.clone(),
                access_key_id: s3.access_key_id.clone(),
                secret_access_key: resolve(&s3.secret_access_key)
                    .map_err(|s| ("s3.secret_access_key", s))?,
            }
        }
        (BackendKind::S3, None) => return Err(("s3", SecretStatus::Unset)),
        (BackendKind::Rest, _) => BackendSpec::Rest {
            url: r.location.clone(),
            auth: match &r.rest {
                Some(rest) => Some(RestAuth {
                    username: rest.username.clone(),
                    password: resolve(&rest.password).map_err(|s| ("rest.password", s))?,
                }),
                None => None,
            },
        },
    };
    Ok(RepoSpec {
        backend,
        password,
        cache_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("pw");
        std::fs::write(&p, "hunter2\r\n").unwrap();
        let s = read_secret_file(&p).unwrap();
        assert_eq!(s.expose(), "hunter2");
        assert!(!format!("{s:?}").contains("hunter2"));
        std::fs::write(&p, "\n").unwrap();
        assert_eq!(read_secret_file(&p).unwrap_err(), SecretStatus::Empty);
        assert_eq!(
            read_secret_file(&dir.path().join("nope")).unwrap_err(),
            SecretStatus::Missing
        );
        assert_eq!(status(&SecretRef::default()), SecretStatus::Unset);
    }
}
