//! Domain model: sources, repositories and destinations (PLAN.md §3), plus validation.
//!
//! These types are the TOML configuration schema and the API representation at the same
//! time. They hold secret *references* (file paths, environment variable names), never
//! secret values, so they are safe to serialize back to disk and to API clients.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// Minimum deferred-deletion grace. Upstream's default is 23h; shorter values make
/// overlapping backups unrestorable after a prune (ADR 0002).
pub const MIN_KEEP_DELETE_SECS: i64 = 23 * 3600;
pub const DEFAULT_KEEP_DELETE: &str = "48h";
pub const MAX_NAME_LEN: usize = 100;

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn default_keep_delete() -> String {
    DEFAULT_KEEP_DELETE.to_string()
}

fn default_timezone() -> String {
    "UTC".to_string()
}

fn is_utc(tz: &str) -> bool {
    tz == "UTC"
}

/// Where a secret value comes from. Exactly one field must be set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretRef {
    /// Absolute path of a file holding the secret; one trailing newline is stripped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>)]
    pub file: Option<PathBuf>,
    /// Name of an environment variable of the server process holding the secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
}

impl SecretRef {
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            file: Some(path.into()),
            env: None,
        }
    }

    /// Short description for logs/UI, e.g. `file:/run/secrets/pw`. Never the value.
    pub fn describe(&self) -> String {
        match (&self.file, &self.env) {
            (Some(f), _) => format!("file:{}", f.display()),
            (None, Some(e)) => format!("env:{e}"),
            (None, None) => "unset".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    /// Local filesystem directory (`location` is an absolute path).
    Local,
    /// S3-compatible object storage (`location` is `s3://<bucket>[/<prefix>]`).
    S3,
    /// Restic REST server protocol, e.g. `rest-server` (`location` is
    /// `http(s)://<host>[:<port>][/<path>]`, without credentials).
    Rest,
}

/// HTTP basic authentication for a REST server. Omit `rest` for a server running without
/// authentication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestOptions {
    pub username: String,
    /// HTTP password reference (not the repository password).
    pub password: SecretRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct S3Options {
    /// Endpoint URL, e.g. `https://s3.eu-central-1.amazonaws.com`.
    pub endpoint: String,
    #[serde(default = "default_region")]
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: SecretRef,
}

fn default_region() -> String {
    "us-east-1".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    pub id: Uuid,
    pub name: String,
    pub backend: BackendKind,
    pub location: String,
    /// Required for `s3`, forbidden for `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3: Option<S3Options>,
    /// HTTP authentication for backend `rest`; forbidden for other backends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest: Option<RestOptions>,
    /// Repository password reference.
    pub password: SecretRef,
    /// Five-field cron expression for scheduled maintenance: apply every destination's
    /// retention policy (forget), then prune. Setting it declares that this service owns
    /// maintenance of the repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance_cron: Option<String>,
    /// Five-field cron expression for scheduled integrity checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_cron: Option<String>,
    /// Scheduled checks also read and verify all pack data (downloads the repository).
    #[serde(default, skip_serializing_if = "is_false")]
    pub check_read_data: bool,
    /// IANA time zone for `maintenance_cron` and `check_cron`.
    #[serde(default = "default_timezone", skip_serializing_if = "is_utc")]
    pub timezone: String,
    /// Deferred-deletion grace for prune, e.g. `48h`. Minimum 23h.
    #[serde(default = "default_keep_delete")]
    pub keep_delete: String,
    /// Overlapping maintenance with backups is not supported in v1; must be `false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub maintenance_overlap: bool,
    /// Other programs (Restic, Rustic, another instance) may write to this repository.
    /// Prune is then refused and `maintenance_cron` is not allowed: this service cannot
    /// keep their backups from overlapping a prune (PLAN.md §11).
    #[serde(default, skip_serializing_if = "is_false")]
    pub shared: bool,
}

/// Retention per destination. At least one rule must keep a snapshot (delete-all is rejected).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hourly: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yearly: Option<u32>,
}

impl Retention {
    pub fn keeps_something(&self) -> bool {
        [
            self.last,
            self.hourly,
            self.daily,
            self.weekly,
            self.monthly,
            self.yearly,
        ]
        .iter()
        .any(|v| v.unwrap_or(0) > 0)
    }
}

/// A source → repository mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub repository_id: Uuid,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    pub retention: Retention,
    /// Five-field backup cron in the source's time zone. Omit for manual-only backups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// Overrides the source's `max_backup_age` for this destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_backup_age: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub id: Uuid,
    pub name: String,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// Absolute local paths to protect.
    #[schema(value_type = Vec<String>)]
    pub paths: Vec<PathBuf>,
    /// Gitignore-style exclude globs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// IANA time zone for this source's backup schedules.
    #[serde(default = "default_timezone")]
    pub timezone: String,
    /// Freshness objective, e.g. `30h`. A destination older than this is stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_backup_age: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<Destination>,
}

/// One validation problem, addressed by a path into the configuration document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Issue {
    /// e.g. `sources[0].destinations[1].retention`.
    pub field: String,
    pub message: String,
}

#[derive(Default)]
pub struct Issues(pub Vec<Issue>);

impl Issues {
    pub fn push(&mut self, field: impl Into<String>, message: impl Into<String>) {
        self.0.push(Issue {
            field: field.into(),
            message: message.into(),
        });
    }
}

/// Context needed for checks that involve host settings.
pub struct ValidationContext<'a> {
    pub state_dir: Option<&'a Path>,
    /// Directory restores are written into (none: restores disabled).
    pub restore_root: Option<&'a Path>,
}

/// Validates the full set of sources and repositories.
pub fn validate(
    repositories: &[Repository],
    sources: &[Source],
    ctx: &ValidationContext<'_>,
    issues: &mut Issues,
) {
    let mut ids: HashMap<Uuid, String> = HashMap::new();
    let mut names = HashSet::new();
    let mut locations: HashMap<String, String> = HashMap::new();
    for (i, r) in repositories.iter().enumerate() {
        let at = format!("repositories[{i}]");
        if let Some(prev) = ids.insert(r.id, at.clone()) {
            issues.push(format!("{at}.id"), format!("duplicate id (also {prev})"));
        }
        check_name(&r.name, &format!("{at}.name"), issues);
        if !names.insert(r.name.to_lowercase()) {
            issues.push(format!("{at}.name"), "duplicate repository name");
        }
        match location_key(r) {
            Ok(key) => {
                if let Some(prev) = locations.insert(key, at.clone()) {
                    issues.push(
                        format!("{at}.location"),
                        format!("same storage location as {prev}"),
                    );
                }
            }
            Err(msg) => issues.push(format!("{at}.location"), msg),
        }
        match (r.backend, &r.rest) {
            (BackendKind::Rest, Some(rest)) => {
                if rest.username.is_empty() {
                    issues.push(format!("{at}.rest.username"), "must not be empty");
                } else if rest.username.contains(':') || rest.username.chars().any(char::is_control)
                {
                    issues.push(
                        format!("{at}.rest.username"),
                        "must not contain \":\" or control characters",
                    );
                }
                check_secret_ref(&rest.password, &format!("{at}.rest.password"), issues);
            }
            (_, Some(_)) => issues.push(format!("{at}.rest"), "only allowed for backend \"rest\""),
            (_, None) => {}
        }
        match (r.backend, &r.s3) {
            (BackendKind::Local | BackendKind::Rest, Some(_)) => {
                issues.push(format!("{at}.s3"), "only allowed for backend \"s3\"")
            }
            (BackendKind::S3, None) => {
                issues.push(format!("{at}.s3"), "required for backend \"s3\"")
            }
            (BackendKind::S3, Some(s3)) => {
                if !(s3.endpoint.starts_with("https://") || s3.endpoint.starts_with("http://")) {
                    issues.push(format!("{at}.s3.endpoint"), "must be an http(s) URL");
                }
                if s3.access_key_id.trim().is_empty() {
                    issues.push(format!("{at}.s3.access_key_id"), "must not be empty");
                }
                check_secret_ref(
                    &s3.secret_access_key,
                    &format!("{at}.s3.secret_access_key"),
                    issues,
                );
            }
            (BackendKind::Local | BackendKind::Rest, None) => {}
        }
        check_secret_ref(&r.password, &format!("{at}.password"), issues);
        for (field, cron) in [
            ("maintenance_cron", &r.maintenance_cron),
            ("check_cron", &r.check_cron),
        ] {
            if let Some(c) = cron {
                check_cron(c, &format!("{at}.{field}"), issues);
            }
        }
        if jiff::tz::TimeZone::get(&r.timezone).is_err() {
            issues.push(format!("{at}.timezone"), "unknown IANA time zone");
        }
        if r.shared && r.maintenance_cron.is_some() {
            issues.push(
                format!("{at}.maintenance_cron"),
                "not allowed for a shared repository (other writers could overlap a prune)",
            );
        }
        match parse_duration(&r.keep_delete) {
            Ok(secs) if secs < MIN_KEEP_DELETE_SECS => issues.push(
                format!("{at}.keep_delete"),
                "must be at least 23h (shorter grace can make overlapping backups unrestorable)",
            ),
            Ok(_) => {}
            Err(msg) => issues.push(format!("{at}.keep_delete"), msg),
        }
        if r.maintenance_overlap {
            issues.push(
                format!("{at}.maintenance_overlap"),
                "overlapping maintenance with backups is not supported",
            );
        }
        if let Some(dir) = ctx.state_dir
            && r.backend == BackendKind::Local
            && overlaps(Path::new(&r.location), dir)
        {
            issues.push(format!("{at}.location"), "overlaps the state directory");
        }
        if let Some(dir) = ctx.restore_root
            && r.backend == BackendKind::Local
            && overlaps(Path::new(&r.location), dir)
        {
            issues.push(format!("{at}.location"), "overlaps the restore root");
        }
    }

    let repo_by_id: HashMap<Uuid, &Repository> = repositories.iter().map(|r| (r.id, r)).collect();
    let mut names = HashSet::new();
    for (i, s) in sources.iter().enumerate() {
        let at = format!("sources[{i}]");
        if let Some(prev) = ids.insert(s.id, at.clone()) {
            issues.push(format!("{at}.id"), format!("duplicate id (also {prev})"));
        }
        check_name(&s.name, &format!("{at}.name"), issues);
        if !names.insert(s.name.to_lowercase()) {
            issues.push(format!("{at}.name"), "duplicate source name");
        }
        if s.paths.is_empty() {
            issues.push(format!("{at}.paths"), "at least one path is required");
        }
        for (j, p) in s.paths.iter().enumerate() {
            let field = format!("{at}.paths[{j}]");
            if let Err(msg) = check_abs_path(p) {
                issues.push(&field, msg);
                continue;
            }
            for (k, q) in s.paths.iter().enumerate().take(j) {
                if overlaps(p, q) {
                    issues.push(&field, format!("overlaps paths[{k}]"));
                }
            }
            if let Some(dir) = ctx.state_dir
                && overlaps(p, dir)
            {
                issues.push(&field, "overlaps the state directory");
            }
        }
        for (j, e) in s.exclude.iter().enumerate() {
            if e.trim().is_empty() || e.contains('\0') {
                issues.push(format!("{at}.exclude[{j}]"), "must be a non-empty glob");
            }
        }
        if jiff::tz::TimeZone::get(&s.timezone).is_err() {
            issues.push(format!("{at}.timezone"), "unknown IANA time zone");
        }
        if let Some(d) = &s.max_backup_age {
            check_positive_duration(d, &format!("{at}.max_backup_age"), issues);
        }
        let mut seen = HashSet::new();
        for (j, d) in s.destinations.iter().enumerate() {
            let dat = format!("{at}.destinations[{j}]");
            if !seen.insert(d.repository_id) {
                issues.push(
                    format!("{dat}.repository_id"),
                    "repository already used by this source",
                );
            }
            match repo_by_id.get(&d.repository_id) {
                None => issues.push(format!("{dat}.repository_id"), "unknown repository"),
                Some(r) if r.backend == BackendKind::Local => {
                    if s.paths.iter().any(|p| overlaps(p, Path::new(&r.location))) {
                        issues.push(
                            format!("{dat}.repository_id"),
                            "repository location overlaps a source path (would back up into itself)",
                        );
                    }
                }
                Some(_) => {}
            }
            if !d.retention.keeps_something() {
                issues.push(
                    format!("{dat}.retention"),
                    "must keep at least one snapshot (delete-all is not allowed)",
                );
            }
            if let Some(cron) = &d.cron {
                check_cron(cron, &format!("{dat}.cron"), issues);
            }
            if let Some(age) = &d.max_backup_age {
                check_positive_duration(age, &format!("{dat}.max_backup_age"), issues);
            }
        }
    }
}

fn check_name(name: &str, field: &str, issues: &mut Issues) {
    if name.trim().is_empty() {
        issues.push(field, "must not be empty");
    } else if name.chars().count() > MAX_NAME_LEN {
        issues.push(field, format!("must be at most {MAX_NAME_LEN} characters"));
    } else if name.chars().any(char::is_control) {
        issues.push(field, "must not contain control characters");
    } else if name.trim() != name {
        issues.push(field, "must not start or end with whitespace");
    }
}

fn check_secret_ref(r: &SecretRef, field: &str, issues: &mut Issues) {
    match (&r.file, &r.env) {
        (Some(_), Some(_)) | (None, None) => {
            issues.push(field, "set exactly one of \"file\" or \"env\"")
        }
        (Some(f), None) => {
            if let Err(msg) = check_abs_path(f) {
                issues.push(format!("{field}.file"), msg);
            }
        }
        (None, Some(e)) => {
            let ok = !e.is_empty()
                && e.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !e.starts_with(|c: char| c.is_ascii_digit());
            if !ok {
                issues.push(
                    format!("{field}.env"),
                    "must be a valid environment variable name",
                );
            }
        }
    }
}

fn check_cron(expr: &str, field: &str, issues: &mut Issues) {
    if let Err(e) = parse_cron(expr) {
        issues.push(field, e);
    }
}

/// Parses a five-field cron expression (minute hour day-of-month month day-of-week).
pub fn parse_cron(expr: &str) -> Result<croner::Cron, String> {
    if expr.split_whitespace().count() != 5 {
        return Err("must be a five-field cron expression (minute hour dom month dow)".into());
    }
    croner::parser::CronParser::builder()
        .seconds(croner::parser::Seconds::Disallowed)
        .year(croner::parser::Year::Disallowed)
        .build()
        .parse(expr)
        .map_err(|e| format!("invalid cron expression: {e}"))
}

fn check_positive_duration(d: &str, field: &str, issues: &mut Issues) {
    match parse_duration(d) {
        Ok(s) if s <= 0 => issues.push(field, "must be positive"),
        Ok(_) => {}
        Err(msg) => issues.push(field, msg),
    }
}

/// Parses a human duration such as `30h`, `7d` or `1h 30m` into seconds.
pub fn parse_duration(d: &str) -> Result<i64, String> {
    // Calendar units (days and larger) are treated as fixed 24h days.
    let span: jiff::Span = d
        .parse()
        .map_err(|_| format!("invalid duration {d:?} (examples: \"30h\", \"7d\", \"1h 30m\")"))?;
    span.total(jiff::SpanTotal::from(jiff::Unit::Second).days_are_24_hours())
        .map(|s| s as i64)
        .map_err(|e| format!("invalid duration {d:?}: {e}"))
}

/// Absolute, normalized path: no `.`/`..` components, no NUL.
pub fn check_abs_path(p: &Path) -> Result<(), String> {
    let s = p.as_os_str().as_encoded_bytes();
    if s.contains(&0) {
        return Err("must not contain NUL".into());
    }
    if !p.is_absolute() {
        return Err("must be an absolute path".into());
    }
    if p.components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err("must not contain \".\" or \"..\" components".into());
    }
    Ok(())
}

/// Whether one path is equal to, or nested inside, the other (lexical comparison).
pub fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Normalized storage location used to detect two configurations of the same place.
pub fn location_key(r: &Repository) -> Result<String, String> {
    match r.backend {
        BackendKind::Local => {
            let p = Path::new(&r.location);
            check_abs_path(p)?;
            Ok(format!(
                "local:{}",
                p.components().collect::<PathBuf>().display()
            ))
        }
        BackendKind::S3 => {
            let (bucket, prefix) = parse_s3_location(&r.location)?;
            let endpoint =
                r.s3.as_ref()
                    .map(|s| s.endpoint.trim_end_matches('/').to_lowercase())
                    .unwrap_or_default();
            Ok(format!("s3:{endpoint}/{bucket}/{prefix}"))
        }
        BackendKind::Rest => Ok(format!("rest:{}", parse_rest_location(&r.location)?)),
    }
}

/// Validates a REST server URL and returns it normalized: lowercase scheme and host, no
/// default port, no trailing `/`. Credentials belong in [`RestOptions`], not the URL.
pub fn parse_rest_location(location: &str) -> Result<String, String> {
    const SHAPE: &str = "must look like http(s)://<host>[:<port>][/<path>]";
    let u = url::Url::parse(location).map_err(|_| SHAPE)?;
    if !matches!(u.scheme(), "http" | "https") || u.host().is_none() {
        return Err(SHAPE.into());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(
            "must not contain credentials: set the server username and password separately".into(),
        );
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err("must not contain a query or fragment".into());
    }
    let path = u.path().trim_end_matches('/');
    // `Url` already resolves `.`/`..` segments; an encoded `/` would make two spellings
    // of one location.
    if path.contains("//") || path.to_ascii_lowercase().contains("%2f") {
        return Err("path must not contain empty segments or encoded \"/\"".into());
    }
    let host = u.host_str().unwrap_or_default();
    Ok(match u.port() {
        Some(p) => format!("{}://{host}:{p}{path}", u.scheme()),
        None => format!("{}://{host}{path}", u.scheme()),
    })
}

/// Splits `s3://bucket/prefix` into bucket and normalized prefix (no leading/trailing `/`).
pub fn parse_s3_location(location: &str) -> Result<(String, String), String> {
    let rest = location
        .strip_prefix("s3://")
        .ok_or("must look like s3://<bucket>[/<prefix>]")?;
    let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    let bucket_ok = (3..=63).contains(&bucket.len())
        && bucket
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.');
    if !bucket_ok {
        return Err("invalid bucket name".into());
    }
    let prefix = prefix.trim_matches('/');
    if prefix.split('/').any(|seg| seg == ".." || seg == ".") || prefix.contains("//") {
        return Err("prefix must not contain empty, \".\" or \"..\" segments".into());
    }
    Ok((bucket.to_string(), prefix.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str, location: &str) -> Repository {
        Repository {
            id: Uuid::new_v4(),
            name: name.into(),
            backend: BackendKind::Local,
            location: location.into(),
            s3: None,
            rest: None,
            password: SecretRef::file("/run/secrets/pw"),
            maintenance_cron: None,
            check_cron: None,
            keep_delete: DEFAULT_KEEP_DELETE.into(),
            maintenance_overlap: false,
            check_read_data: false,
            timezone: "UTC".into(),
            shared: false,
        }
    }

    fn source(name: &str, paths: &[&str], repos: &[&Repository]) -> Source {
        Source {
            id: Uuid::new_v4(),
            name: name.into(),
            enabled: true,
            paths: paths.iter().map(PathBuf::from).collect(),
            exclude: vec![],
            timezone: "Australia/Melbourne".into(),
            max_backup_age: Some("30h".into()),
            destinations: repos
                .iter()
                .map(|r| Destination {
                    repository_id: r.id,
                    cron: Some("0 2 * * *".into()),
                    enabled: true,
                    retention: Retention {
                        daily: Some(7),
                        ..Default::default()
                    },
                    max_backup_age: None,
                })
                .collect(),
        }
    }

    fn issues(repos: &[Repository], sources: &[Source]) -> Vec<Issue> {
        let mut out = Issues::default();
        validate(
            repos,
            sources,
            &ValidationContext {
                state_dir: Some(Path::new("/var/lib/bm")),
                restore_root: None,
            },
            &mut out,
        );
        out.0
    }

    fn fields(v: &[Issue]) -> Vec<&str> {
        v.iter().map(|i| i.field.as_str()).collect()
    }

    #[test]
    fn valid_config_has_no_issues() {
        let r = repo("NAS", "/repos/nas");
        let s = source("Apps", &["/data/apps"], &[&r]);
        assert_eq!(issues(&[r], &[s]), vec![]);
    }

    #[test]
    fn rejects_delete_all_retention_and_unknown_repo() {
        let r = repo("NAS", "/repos/nas");
        let mut s = source("Apps", &["/data/apps"], &[&r]);
        s.destinations[0].retention = Retention {
            daily: Some(0),
            ..Default::default()
        };
        s.destinations.push(Destination {
            repository_id: Uuid::new_v4(),
            cron: None,
            enabled: true,
            retention: Retention {
                last: Some(1),
                ..Default::default()
            },
            max_backup_age: None,
        });
        assert_eq!(
            fields(&issues(&[r], &[s])),
            [
                "sources[0].destinations[0].retention",
                "sources[0].destinations[1].repository_id"
            ]
        );
    }

    #[test]
    fn rejects_unsafe_paths_and_overlaps() {
        let r = repo("NAS", "/data/apps/repo");
        let s = source(
            "Apps",
            &[
                "relative",
                "/data/../etc",
                "/data/apps",
                "/data/apps/x",
                "/var/lib",
            ],
            &[&r],
        );
        let got = issues(&[r], &[s]);
        assert_eq!(
            fields(&got),
            [
                "sources[0].paths[0]",
                "sources[0].paths[1]",
                "sources[0].paths[3]",
                "sources[0].paths[4]",
                "sources[0].destinations[0].repository_id",
            ],
            "{got:#?}"
        );
    }

    #[test]
    fn rejects_duplicates_and_aliases() {
        let a = repo("NAS", "/repos/nas");
        let mut b = repo("nas", "/repos//nas/");
        b.id = a.id;
        let got = issues(&[a, b], &[]);
        assert_eq!(
            fields(&got),
            [
                "repositories[1].id",
                "repositories[1].name",
                "repositories[1].location"
            ]
        );
    }

    #[test]
    fn rejects_bad_schedule_grace_and_secrets() {
        let mut r = repo("NAS", "/repos/nas");
        r.maintenance_cron = Some("0 0 3 * * 0".into()); // six fields
        r.keep_delete = "1h".into();
        r.password = SecretRef::default();
        r.maintenance_overlap = true;
        r.timezone = "Nowhere/Land".into();
        let mut s = source("Apps", &["/data"], &[&r]);
        s.destinations[0].cron = Some("61 * * * *".into());
        s.timezone = "Mars/Olympus".into();
        s.max_backup_age = Some("soon".into());
        let got = issues(&[r], &[s]);
        assert_eq!(
            fields(&got),
            [
                "repositories[0].password",
                "repositories[0].maintenance_cron",
                "repositories[0].timezone",
                "repositories[0].keep_delete",
                "repositories[0].maintenance_overlap",
                "sources[0].timezone",
                "sources[0].max_backup_age",
                "sources[0].destinations[0].cron",
            ],
            "{got:#?}"
        );
    }

    #[test]
    fn shared_repositories_have_no_scheduled_maintenance() {
        let mut r = repo("NAS", "/repos/nas");
        r.shared = true;
        r.check_cron = Some("0 4 * * *".into());
        assert_eq!(issues(std::slice::from_ref(&r), &[]), vec![]);
        r.maintenance_cron = Some("0 3 * * 0".into());
        assert_eq!(
            fields(&issues(&[r], &[])),
            ["repositories[0].maintenance_cron"]
        );
    }

    #[test]
    fn s3_locations_normalize() {
        let mut r = repo("Off", "s3://bucket-1/a/b/");
        r.backend = BackendKind::S3;
        r.s3 = Some(S3Options {
            endpoint: "https://S3.example.com/".into(),
            region: "us-east-1".into(),
            access_key_id: "AK".into(),
            secret_access_key: SecretRef {
                file: None,
                env: Some("S3_SECRET".into()),
            },
        });
        assert_eq!(
            location_key(&r).unwrap(),
            "s3:https://s3.example.com/bucket-1/a/b"
        );
        assert!(parse_s3_location("s3://Bad_Bucket").is_err());
        assert!(parse_s3_location("s3://bucket/a/../b").is_err());
        assert_eq!(issues(&[r], &[]), vec![]);
    }

    #[test]
    fn rest_locations_normalize_and_validate() {
        let mut r = repo("Rest", "HTTPS://Backup.Example:443/a/b/");
        r.backend = BackendKind::Rest;
        assert_eq!(location_key(&r).unwrap(), "rest:https://backup.example/a/b");
        assert_eq!(
            parse_rest_location("http://h:8000").unwrap(),
            "http://h:8000"
        );
        for bad in [
            "rest:http://h/",
            "ftp://h/",
            "http://u:p@h/",
            "http://h/?x=1",
            "http://h/a//b",
            "http://h/a%2Fb",
            "/srv/repo",
        ] {
            assert!(parse_rest_location(bad).is_err(), "{bad}");
        }
        assert_eq!(issues(std::slice::from_ref(&r), &[]), vec![]);

        r.rest = Some(RestOptions {
            username: "a:b".into(),
            password: SecretRef::default(),
        });
        r.s3 = Some(S3Options {
            endpoint: "https://s3".into(),
            region: "us-east-1".into(),
            access_key_id: "AK".into(),
            secret_access_key: SecretRef {
                file: None,
                env: Some("X".into()),
            },
        });
        assert_eq!(
            fields(&issues(std::slice::from_ref(&r), &[])),
            [
                "repositories[0].rest.username",
                "repositories[0].rest.password",
                "repositories[0].s3"
            ]
        );
        r.backend = BackendKind::Local;
        r.location = "/srv/repo".into();
        r.s3 = None;
        assert_eq!(fields(&issues(&[r], &[])), ["repositories[0].rest"]);
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30h"), Ok(30 * 3600));
        assert_eq!(parse_duration("2d"), Ok(48 * 3600));
        assert_eq!(parse_duration("1h 30m"), Ok(5400));
        assert!(parse_duration("forever").is_err());
    }
}
