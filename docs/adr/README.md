# Architecture Decision Records

Each ADR records one substantive decision or deviation from `PLAN.md`.

- File name: `NNNN-short-title.md`, numbered sequentially, never renumbered.
- Status: `Proposed`, `Accepted`, `Superseded by NNNN`, or `Rejected`.
- Sections: Context, Decision, Consequences, Evidence (tests/commands that back the decision).
- Superseding an ADR: add a new one and update the old one's status line only.

| ADR | Title | Status |
|---|---|---|
| [0001](0001-rustic-version-and-backends.md) | Rustic version, backend features and adapter boundary | Accepted |
| [0002](0002-concurrency-and-maintenance-safety.md) | Concurrency and maintenance safety profile | Accepted |
| [0003](0003-worker-isolation.md) | Worker isolation: in-process blocking workers | Accepted |
| [0004](0004-libc-and-packaging.md) | Static musl binaries and distroless runtime image | Accepted |
| [0005](0005-configuration-and-api-foundation.md) | Configuration schema, state store and API conventions | Accepted |
| [0006](0006-scheduling-queue-and-health.md) | Scheduling, operation queue, health and metrics | Accepted |
| [0007](0007-recovery-api.md) | Recovery API: browsing, downloads and restores | Accepted |
| [0008](0008-retention-and-maintenance.md) | Retention and repository maintenance | Accepted |
| [0009](0009-web-frontend.md) | Web frontend | Accepted |
| [0010](0010-release-and-upgrades.md) | Release pipeline, image and upgrades | Accepted |
| [0011](0011-ui-wording-and-source-page.md) | Plain backup wording, quiet insecure mode, simpler source pages | Accepted |
| [0012](0012-rest-backend.md) | Restic REST server backend | Accepted |
| [0013](0013-destination-backup-schedules.md) | Destination backup schedules and home page stats | Accepted |
| [0014](0014-destination-backup-actions.md) | Manual backup actions per destination | Accepted |
