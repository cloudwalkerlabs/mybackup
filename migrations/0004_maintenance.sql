-- M4: forget and prune operations, repository schedules (maintenance, checks).
-- SQLite cannot alter a CHECK constraint, so the operations table is rebuilt again (same
-- columns, same seq values; nothing references it).

CREATE TABLE operations_new (
    seq              INTEGER PRIMARY KEY AUTOINCREMENT,
    id               TEXT NOT NULL UNIQUE,
    kind             TEXT NOT NULL CHECK (kind IN ('backup', 'init', 'check', 'restore', 'forget', 'prune')),
    run_id           TEXT REFERENCES runs (id),
    source_id        TEXT,
    repository_id    TEXT NOT NULL,
    state            TEXT NOT NULL,
    params           TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(params)),
    attempt          INTEGER NOT NULL DEFAULT 0,
    max_attempts     INTEGER NOT NULL,
    not_before       TEXT,
    cancel_requested INTEGER NOT NULL DEFAULT 0,
    config_revision  TEXT,
    created_at       TEXT NOT NULL,
    started_at       TEXT,
    heartbeat_at     TEXT,
    finished_at      TEXT,
    error_category   TEXT,
    error_detail     TEXT,
    snapshot_id      TEXT,
    progress         TEXT CHECK (progress IS NULL OR json_valid(progress)),
    result           TEXT CHECK (result IS NULL OR json_valid(result)),
    reconciled       INTEGER NOT NULL DEFAULT 0,
    idempotency_key  TEXT
);

INSERT INTO operations_new (seq, id, kind, run_id, source_id, repository_id, state, params,
    attempt, max_attempts, not_before, cancel_requested, config_revision, created_at,
    started_at, heartbeat_at, finished_at, error_category, error_detail, snapshot_id,
    progress, result, reconciled, idempotency_key)
SELECT seq, id, kind, run_id, source_id, repository_id, state, params,
    attempt, max_attempts, not_before, cancel_requested, config_revision, created_at,
    started_at, heartbeat_at, finished_at, error_category, error_detail, snapshot_id,
    progress, result, reconciled, idempotency_key
FROM operations;

DROP TABLE operations;
ALTER TABLE operations_new RENAME TO operations;

CREATE INDEX operations_pending ON operations (state, seq)
    WHERE state IN ('queued', 'retry_wait', 'running', 'cancel_requested');
CREATE INDEX operations_run ON operations (run_id);
CREATE INDEX operations_destination ON operations (source_id, repository_id, kind, seq);
CREATE INDEX operations_repository ON operations (repository_id, kind, seq);
CREATE UNIQUE INDEX operations_idempotency ON operations (repository_id, kind, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE INDEX operations_maintenance ON operations (repository_id, kind, finished_at)
    WHERE kind IN ('forget', 'prune', 'check');

-- Last cron instant handled per repository schedule (`maintenance` or `check`). Advanced in
-- the same transaction that queues the scheduled operations, so a restart never repeats it.
CREATE TABLE repository_schedule_state (
    repository_id TEXT NOT NULL,
    schedule      TEXT NOT NULL CHECK (schedule IN ('maintenance', 'check')),
    cron          TEXT NOT NULL,
    timezone      TEXT NOT NULL,
    last_tick     TEXT NOT NULL,
    PRIMARY KEY (repository_id, schedule)
);
