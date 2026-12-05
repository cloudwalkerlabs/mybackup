-- M2: persistent run/operation queue, schedule state and cached repository evidence.
-- All timestamps are RFC 3339 UTC strings (lexicographically ordered).

-- One logical source execution (manual or scheduled), fanned out into one backup
-- operation per destination. `state` is an aggregate of its operations.
CREATE TABLE runs (
    seq             INTEGER PRIMARY KEY AUTOINCREMENT, -- creation order, pagination cursor
    id              TEXT NOT NULL UNIQUE,             -- UUID
    source_id       TEXT NOT NULL,
    trigger         TEXT NOT NULL CHECK (trigger IN ('manual', 'scheduled')),
    scheduled_for   TEXT,                             -- cron instant of a scheduled run
    idempotency_key TEXT,
    state           TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    started_at      TEXT,
    finished_at     TEXT,
    -- A cron instant produces at most one run, also across restarts.
    UNIQUE (source_id, scheduled_for),
    UNIQUE (source_id, idempotency_key)
);
CREATE INDEX runs_source ON runs (source_id);
CREATE INDEX runs_active ON runs (state) WHERE state IN ('queued', 'running');

-- A bounded repository activity: a destination backup, repository init or check.
CREATE TABLE operations (
    seq              INTEGER PRIMARY KEY AUTOINCREMENT, -- admission order (FIFO), cursor
    id               TEXT NOT NULL UNIQUE,            -- UUID
    kind             TEXT NOT NULL CHECK (kind IN ('backup', 'init', 'check')),
    run_id           TEXT REFERENCES runs (id),
    source_id        TEXT,
    repository_id    TEXT NOT NULL,
    state            TEXT NOT NULL,
    params           TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(params)),
    attempt          INTEGER NOT NULL DEFAULT 0,      -- attempts started so far
    max_attempts     INTEGER NOT NULL,
    not_before       TEXT,                            -- retry_wait until
    cancel_requested INTEGER NOT NULL DEFAULT 0,
    config_revision  TEXT,                            -- captured when the attempt started
    created_at       TEXT NOT NULL,
    started_at       TEXT,
    heartbeat_at     TEXT,
    finished_at      TEXT,
    error_category   TEXT,
    error_detail     TEXT,
    snapshot_id      TEXT,
    progress         TEXT CHECK (progress IS NULL OR json_valid(progress)),
    result           TEXT CHECK (result IS NULL OR json_valid(result)),
    reconciled       INTEGER NOT NULL DEFAULT 0       -- outcome established after a restart
);
CREATE INDEX operations_pending ON operations (state, seq)
    WHERE state IN ('queued', 'retry_wait', 'running', 'cancel_requested');
CREATE INDEX operations_run ON operations (run_id);
CREATE INDEX operations_destination ON operations (source_id, repository_id, kind, seq);
CREATE INDEX operations_repository ON operations (repository_id, kind, seq);

-- Last cron instant handled per source. Advanced in the same transaction that inserts the
-- scheduled run, so a restart never re-enqueues a tick.
CREATE TABLE schedule_state (
    source_id   TEXT PRIMARY KEY,
    cron        TEXT NOT NULL,
    timezone    TEXT NOT NULL,
    last_tick   TEXT NOT NULL
);

-- Cached connectivity evidence per repository (operations and connectivity tests).
CREATE TABLE repository_status (
    repository_id       TEXT PRIMARY KEY,
    last_ok_at          TEXT,
    last_error_at       TEXT,
    last_error_category TEXT
);
