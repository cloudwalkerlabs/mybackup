//! Application-level repository location, translated to `rustic_backend` options.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use rustic_backend::BackendOptions;

/// A secret value. `Debug`/`Display` never print the contents.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[derive(Debug, Clone)]
pub enum BackendSpec {
    /// Local filesystem directory.
    Local { path: PathBuf },
    /// S3-compatible object storage via Rustic's opendal backend.
    S3 {
        /// e.g. `https://s3.amazonaws.com` or `http://127.0.0.1:9000` for MinIO.
        endpoint: String,
        bucket: String,
        /// Key prefix inside the bucket.
        root: String,
        region: String,
        access_key_id: String,
        secret_access_key: Secret,
    },
}

#[derive(Debug, Clone)]
pub struct RepoSpec {
    pub backend: BackendSpec,
    pub password: Secret,
    /// Rustic metadata cache directory. `None` disables the cache.
    pub cache_dir: Option<PathBuf>,
}

pub(crate) fn to_backend_options(spec: &BackendSpec) -> BackendOptions {
    match spec {
        BackendSpec::Local { path } => {
            BackendOptions::default().repository(path.to_string_lossy().into_owned())
        }
        BackendSpec::S3 {
            endpoint,
            bucket,
            root,
            region,
            access_key_id,
            secret_access_key,
        } => {
            let mut o = BTreeMap::new();
            o.insert("endpoint".into(), endpoint.clone());
            o.insert("bucket".into(), bucket.clone());
            o.insert("root".into(), root.clone());
            o.insert("region".into(), region.clone());
            o.insert("access_key_id".into(), access_key_id.clone());
            o.insert(
                "secret_access_key".into(),
                secret_access_key.expose().to_string(),
            );
            BackendOptions::default()
                .repository("opendal:s3")
                .options(o)
        }
    }
}
