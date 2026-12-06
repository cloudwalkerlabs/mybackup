# ADR 0014 — Manual backup actions per destination

**Status:** Accepted

## Context

PLAN.md §10 places **Back up now** on the source card. Each repository now has its
own schedule, status and progress under that source, so manual backups need the
same scope.

## Decision

Place **Back up now** in each repository row on Sources and the source Overview.
Send the selected repository ID in the source's existing run request. A failed
destination's **Try again** action uses the same request. The setup wizard's
**Save and back up** action includes the destinations selected during setup.

## Consequences

Operators can start one copy of a source independently of its other repositories.
Request feedback appears in the row that started the backup.

## Evidence

- `repositories show independent schedules and outcomes, and manual backups target one copy`
  verifies the destination list returned by the API for actions on both pages.
