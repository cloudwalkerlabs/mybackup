# ADR 0013 — Destination backup schedules and home page stats

**Status:** Accepted

## Context

PLAN.md §3 deferred destination schedule overrides. Repositories backing up the same
source need independent cadences, such as an hourly local backup and a nightly offsite
backup. The source-level protection badge also hides the timing and outcome of each copy.

## Decision

A backup cron belongs to the destination, the source/repository pair. Without a cron,
the destination runs manually. All destinations use the source time zone. The source
wizard asks for a schedule for each repository, and the repository editor exposes the
same choices.

The scheduler checkpoints each source/repository pair. New or changed effective schedules start at their first observation. Each scheduler pass coalesces missed
ticks per destination and records the cursor advances and queue changes in one
transaction. Due destinations share a run or join an already queued run for the source.
A new run records the latest of the ticks it covers. Manual backup requests still use
their selected repositories.

The home page shows the latest outcome, successful backup time, logical size scanned
when recorded, and next scheduled time per repository. The health API and metrics
continue to expose aggregate status for monitoring. This supersedes the aggregate display
described in ADR 0011. The source page keeps its Overview, History, and Settings tabs.

## Consequences

Pre-release source-level cron settings move to the destinations. The service initializes
destination cursors when it first sees their schedules. A disabled or manual-only
destination has no scheduled work. The freshness objective remains an optional duration
and can be set independently of the schedule.

## Evidence

- `destination_schedules_only_queue_due_repositories` covers independent cadence,
  manual-only backups, queued-run merging and restart.
- `repositories show independent schedules and outcomes…` covers the edit flow,
  repository rows, scanned size and retrying one failed destination in Playwright.
- `wizard configures a different schedule for each selected repository` covers the
  per-repository setup and review steps.
