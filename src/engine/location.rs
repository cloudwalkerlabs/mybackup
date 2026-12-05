//! Application-level repository location, translated to `rustic_backend` options.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use rustic_backend::BackendOptions;
use url::Url;

use super::error::{EngineError, EngineResult, ErrorCategory};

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
    /// Restic REST server protocol (e.g. `rest-server`) via Rustic's REST backend.
    Rest {
        /// `http(s)://host[:port]/path`, without credentials.
        url: String,
        /// HTTP basic authentication; `None` for a server without authentication.
        auth: Option<RestAuth>,
    },
}

#[derive(Debug, Clone)]
pub struct RestAuth {
    pub username: String,
    pub password: Secret,
}

#[derive(Debug, Clone)]
pub struct RepoSpec {
    pub backend: BackendSpec,
    pub password: Secret,
    /// Rustic metadata cache directory. `None` disables the cache.
    pub cache_dir: Option<PathBuf>,
}

pub(crate) fn to_backend_options(spec: &BackendSpec) -> EngineResult<BackendOptions> {
    Ok(match spec {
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
        BackendSpec::Rest { url, auth } => {
            BackendOptions::default().repository(format!("rest:{}", rest_url(url, auth.as_ref())?))
        }
    })
}

/// Builds the URL Rustic's REST backend expects. It takes basic authentication only as URL
/// userinfo; `Url` percent-encodes it, so a password cannot change the authority.
/// The result contains the password: never log it (engine errors pass through
/// [`redact_url_credentials`]).
fn rest_url(url: &str, auth: Option<&RestAuth>) -> EngineResult<String> {
    let invalid = |m: &str| EngineError::new(ErrorCategory::InvalidConfig, m);
    let mut u = Url::parse(url).map_err(|_| invalid("REST URL is not a valid URL"))?;
    if !matches!(u.scheme(), "http" | "https") || u.host().is_none() {
        return Err(invalid("REST URL must be an http(s) URL with a host"));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(invalid("REST URL must not contain credentials"));
    }
    if let Some(a) = auth {
        u.set_username(&a.username)
            .and_then(|()| u.set_password(Some(a.password.expose())))
            .map_err(|()| invalid("REST URL cannot carry credentials"))?;
    }
    Ok(u.into())
}

/// Replaces the userinfo of every URL in `msg` (`scheme://user:pass@host`) with `***`.
///
/// Rustic attaches the raw REST URL, which carries basic-auth credentials, to some of its
/// errors (URL parsing and joining). reqwest strips userinfo before sending, so request
/// errors are already clean; this is the safety net for everything else.
pub(crate) fn redact_url_credentials(msg: &str) -> String {
    const STOP: &str = "/?#`'\"<>()[]{},;";
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || STOP.contains(c))
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => {
                out.push_str("***");
                rest = &tail[at..];
            }
            None => rest = tail,
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rest_url_encodes_credentials() {
        let auth = RestAuth {
            username: "al ice".into(),
            password: Secret::new("p@ss:w/rd#?"),
        };
        let u = rest_url("https://Host.example:8000/repo", Some(&auth)).unwrap();
        assert_eq!(
            u,
            "https://al%20ice:p%40ss%3Aw%2Frd%23%3F@host.example:8000/repo"
        );
        assert_eq!(
            redact_url_credentials(&u),
            "https://***@host.example:8000/repo"
        );
        assert_eq!(rest_url("http://h/", None).unwrap(), "http://h/");
        for bad in ["ftp://h/", "http://u:p@h/", "not a url", "unix:/x"] {
            assert_eq!(
                rest_url(bad, None).unwrap_err().category,
                ErrorCategory::InvalidConfig,
                "{bad}"
            );
        }
    }

    #[test]
    fn redaction_keeps_urls_without_credentials() {
        assert_eq!(
            redact_url_credentials(
                "Joining URL `rest:http://u:s3cret@h:8000/r/` failed; see http://docs/x?a=b@c, a@b"
            ),
            "Joining URL `rest:http://***@h:8000/r/` failed; see http://docs/x?a=b@c, a@b"
        );
        assert_eq!(redact_url_credentials("no urls"), "no urls");
        assert_eq!(redact_url_credentials("x://"), "x://");
        assert_eq!(redact_url_credentials("a://u:p@"), "a://***@");
    }
}
