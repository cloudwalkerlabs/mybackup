-- Operational state only. Sources and repositories live in the TOML configuration;
-- the repository itself is authoritative for snapshots (PLAN.md §3, §4).

-- Every configuration revision that became active.
CREATE TABLE config_revisions (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    revision     TEXT    NOT NULL,
    activated_at TEXT    NOT NULL,           -- RFC 3339 UTC
    origin       TEXT    NOT NULL CHECK (origin IN ('startup', 'reload', 'api'))
);

-- Audit trail of configuration changes and administrative actions. Never holds secrets.
CREATE TABLE audit_events (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    at              TEXT    NOT NULL,        -- RFC 3339 UTC
    action          TEXT    NOT NULL,        -- e.g. source.create, repository.test
    target_kind     TEXT,
    target_id       TEXT,
    config_revision TEXT,
    detail          TEXT    NOT NULL DEFAULT '{}' CHECK (json_valid(detail))
);
CREATE INDEX audit_events_target ON audit_events (target_kind, target_id);

-- Repository identity observed by a successful connectivity test, keyed by the configured
-- repository UUID. Used to detect two configurations pointing at the same repository.
CREATE TABLE repository_identities (
    repository_id        TEXT PRIMARY KEY,   -- configured UUID
    location_key         TEXT NOT NULL,      -- normalized backend location
    engine_repository_id TEXT NOT NULL,      -- Rustic repository id (full hex)
    format_version       INTEGER NOT NULL,
    verified_at          TEXT NOT NULL
);
CREATE INDEX repository_identities_engine ON repository_identities (engine_repository_id);
