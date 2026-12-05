# ADR 0011 — Plain backup wording, quiet insecure mode, simpler source pages

Status: Accepted (2026-12-05).

## Context

User feedback on the M5 UI:

- "Protect"/"Protected" is indirect; users think in terms of backing up.
- The full-width red banner in insecure mode is over the top. PLAN.md §201 asks that
  `--insecure` "emits prominent startup/UI warning".
- The source detail page showed status, a six-column copies table, recent runs, the settings
  form, destination management and removal on one page, which was overwhelming.

## Decision

- **Wording:** source statuses read *Backed up* / *Partly backed up* / *Not backed up*
  (API values `healthy`/`degraded`/`unprotected` are unchanged). A single copy reads
  *Up to date* / *Needs attention* / *Not backed up*, since "partly" only fits a source. Calls to action read
  *Back up a folder* and *Save and back up*.
- **Insecure mode (deviation from PLAN.md §201):** no UI banner. The startup log warning
  stays, and Settings shows sign-in as "Disabled (no password)". Enabling insecure mode is
  already an explicit operator opt-in; the read-only banner is kept because it explains why
  controls are disabled.
- **Source page:** a header (name, status, paths, *Back up now*, *Browse backups*) and three
  link tabs addressed by `?tab=`:
  - *Overview* (default): problem reasons, last/next backup and schedule, and one line per
    copy; a failed copy shows the explanation and a *Try again* button.
  - *History*: runs, with cancel and retry failed copies.
  - *Settings*: folders and schedule, copies (retention, edit, add, remove), remove source.
- **Source cards (deviation from PLAN.md §207):** the Sources page was also too dense. A card
  shows the name (link to the source page), the status, and one sentence: last backup and
  next one; "N of M copies need attention" when partly backed up; the reason when not backed
  up; or a progress bar while a backup runs. Buttons: *Back up now* and *Browse backups*.
  Paths, the per-copy list, the schedule and the *Settings* button moved to the source page.
  The row of status-count badges above the cards was removed as a repeat of the cards.

## Consequences

- The PLAN.md §207 detail-page content is unchanged, only split across tabs.
- Per-copy freshness is one click away (source Overview) instead of on the card; partial
  backups are still explicit on the card.
- Insecure deployments are less visible in the UI; operators rely on their own decision and
  the startup log.

## Evidence

`frontend/e2e/app.spec.ts`, `frontend/e2e/mobile.spec.ts`.
