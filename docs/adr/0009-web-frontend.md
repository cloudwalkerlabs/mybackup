# ADR 0009 — Web frontend

Status: Accepted (M5, 2026-12-05).

## Context

PLAN.md §10 and §14 (M5) ask for a source-first UI covering every user requirement without
the CLI, built only on the public API, embedded in the release binary (§2, §12), keyboard
and mobile usable and tested end to end in a browser. They propose Svelte + TypeScript +
Vite and leave open routing, authentication handling in the browser, how the UI is served
and secured, how a repository password is entered without a shell, and what "mock API for
UI development" should be.

## Decision

**Stack.** Svelte 5 (runes) + TypeScript + Vite in `frontend/`, no UI framework or
component library, no SvelteKit. A ~60-line history router (`router.svelte.ts`). Runtime
dependencies: none besides Svelte. API types are generated from `openapi/v1.yaml` with
`openapi-typescript` and checked in (`src/lib/api-types.ts`); CI fails when they drift.
Generating them exposed duplicate OpenAPI `operationId`s; repeated handler names are now
qualified with their tag (`sources_get`), which keeps the document valid.

**Embedding.** `build.rs` embeds `frontend/dist` with `include_bytes!` (no extra crate).
Without a built UI the binary serves a placeholder page, so `cargo build`/`cargo test` still
work without Node; `BACKUP_MANAGER_REQUIRE_UI=1` turns that into a build error and is set
for musl and e2e builds in CI. `src/web.rs` is the router fallback: hashed `/assets/*` are
served `immutable`, every other non-API `GET` gets the app shell (`no-cache`), and `/api/*`,
`/health/*`, `/metrics` and missing files keep their JSON 404s.

**Security.** The UI is behind the same authentication as the API. The browser's native
HTTP Basic prompt is the login: the page load is challenged, then the browser sends the
cached credentials with same-origin `fetch`, `EventSource` and download links. Nothing is
kept in `localStorage`, cookies or JavaScript. Logging out means closing the browser (a
Basic auth limitation, accepted for a single-administrator tool). UI documents get
`default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:;
connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'` — no
inline scripts or styles (Vite is configured not to inline assets; components never use
`style=` attributes). Mutations send `X-Requested-By` and JSON as the CSRF rules require.
Svelte escapes all text, which covers file names from snapshots.

**Secrets without a shell.** Repository passwords and S3 secret keys may be sent as
`{"value": "…"}` (`SecretInput`). The server writes the value to a new 0600 file in
`<state dir>/secrets/` (directory 0700) and stores only the file reference in the config.
Values are never returned or logged. A failed change deletes the file it just wrote; a
replaced or removed reference to a managed file deletes that file. Read-only mode refuses
values before writing anything. References (`file`, `env`) keep working as before.

**Live data.** One `EventSource` per tab. Events are coalesced (750 ms) into a counter that
pages watch to refetch authoritative REST state; progress events are shown directly. Wait
reasons for queued operations are inferred in the UI from what is running (the API does not
expose admission decisions).

**Status language.** Only `healthy` is green. Degraded sources say how many copies are
current ("1 of 2 copies is current"). Error categories map to plain-language explanations;
raw category, message and ids stay available under "Details".

**Restore targets.** The UI always sends an explicit target folder (generated name by
default) so the preview and the restore it confirms refer to the same directory.

**Development and tests.** Instead of a mock API, development runs Vite against a real
backend (`BM_BACKEND`, proxy for `/api`, `/health`, `/metrics`), and the Playwright suite
starts the real binary with fresh state (`e2e/server.ts`). The UI therefore cannot rely on
anything the API does not do, and no mock can drift. Unit tests (Vitest) cover formatting,
schedules, path tokens and status logic; Playwright covers every user flow, axe-core
(WCAG 2.1 A/AA, serious and critical) on each page, keyboard-only navigation, a phone
viewport (no horizontal overflow) and fails on any CSP violation or browser error.

## Consequences

- PLAN.md §10's "mock API for UI development" is replaced by a real backend (deviation).
- The host-path picker in the new-source wizard is a text field validated by the API;
  there is no endpoint that lists host directories (it would widen the API surface for
  little gain). Paths are typed, one per line.
- Restores, downloads and the SSE stream rely on the browser caching Basic credentials;
  automation keeps using the API directly.
- Node is needed to build the UI (CI and release), never at runtime.
- Snapshots are always read from the repository; the UI has no snapshot state of its own.
  Snapshots written by other tools are browsable and restorable but cannot be attributed to
  a source (that would mean retagging them in the repository, PLAN.md §3; not implemented).

## Evidence

- `frontend/e2e/app.spec.ts`, `frontend/e2e/mobile.spec.ts` (15 browser tests against the
  real server): wizard with inline repository creation and first backup, partial protection
  and retry of only the failed copy, browse/download/restore with checksum comparison and
  conflict refusal, cleanup preview and approval, integrity check, activity filters,
  settings, API validation errors next to fields, keyboard-only use, mobile layouts.
- `tests/web.rs`: UI routes, CSP, cache headers, JSON 404s, authentication; secret values
  stored 0600, never in config or responses, cleaned up on failure/replace/delete, refused
  in read-only mode.
- `frontend/src/lib/*.test.ts`: unit tests.
