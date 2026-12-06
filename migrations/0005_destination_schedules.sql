DROP TABLE schedule_state;

CREATE TABLE destination_schedule_state (
    source_id     TEXT NOT NULL,
    repository_id TEXT NOT NULL,
    cron          TEXT NOT NULL,
    timezone      TEXT NOT NULL,
    last_tick     TEXT NOT NULL,
    PRIMARY KEY (source_id, repository_id)
);
