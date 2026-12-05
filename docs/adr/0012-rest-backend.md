# ADR 0012 — Restic REST server backend

Status: Accepted (post-M6, 2026-12-05)

## Context

ADR 0001 built only the local and `opendal:s3` backends and left `rest` off ("REST is not
MVP. Revisit REST/SFTP after MVP"). PLAN.md §9 asks to "evaluate REST/SFTP via native backend
support and feature cost". Restic's REST protocol, served by `rest-server` (often in
`--append-only` mode) and by several NAS and hosting products, is the most common remote
target for Restic users after S3.

`rustic_backend` 0.8.0 includes a native REST client (`RestBackend`, feature `rest`): reqwest,
retries with exponential backoff, and its own Tokio runtime (like opendal). Reading its
source showed:

- HTTP basic authentication is accepted **only as URL userinfo** (`https://user:pass@host/`).
  There is no separate option.
- reqwest moves userinfo into an `Authorization` header before sending (`extract_authority`),
  so request errors and retry warnings show the URL without credentials. `location()` masks
  the password.
- Rustic's own URL errors (parse failure in `RestBackend::new`, URL join failures) attach the
  **raw URL with credentials** to the error message.
- HTTP 401/403 surface as generic backend errors. Rustic 0.14 cannot tell them apart from
  other HTTP failures (ADR 0001, finding 3).

## Decision

- Turn on `rustic_backend`'s `rest` feature. Its new crates (`backon`, `futures-util`) were
  already in the build through opendal. `url` becomes a direct dependency (already
  transitive). Measured cost: none. The x86_64 release binary is 42.49 MB with the feature
  and 42.53 MB without it (same tree, only the feature toggled, not stripped). The ~30 KB
  difference is within build-to-build noise.
- Configuration: `backend = "rest"`, `location` is the repository URL
  `http(s)://host[:port][/path]`, with no `rest:` prefix, no credentials, no query and no
  fragment. Credentials live in an optional `rest` block:
  `{ username, password = <secret reference> }`. Omit it for a server without
  authentication. The block is forbidden for other backends, and `s3` is forbidden for
  `rest`.
- `location_key` normalizes the URL (lowercase scheme and host, default port dropped,
  trailing `/` removed), so `https://H:443/r/` and `https://h/r` are detected as the same
  location. Different hostnames for one server are still caught by the identity check
  (ADR 0005).
- The engine builds the credentialed URL only inside `src/engine/location.rs`, with `Url`
  percent-encoding the username and password, so a password containing `@`, `/` or `:` cannot
  change the host.
- **Redaction:** the engine validates and parses the URL itself before Rustic sees it, so
  Rustic's parse error (which echoes the URL) is not reachable in practice. As a safety
  net, every `EngineError` message passes through `redact_url_credentials`, which replaces
  the userinfo of any `scheme://…@` URL with `***`. This covers Rustic's join errors and
  any future path that echoes a URL. It is applied in `EngineError::new`, so no call site
  can forget it.
- API: `NewRepository.rest` (`username`, `password: SecretInput`). On `PATCH`:
  `rest_username`, `rest_password`, and `remove_rest_auth`. Adding authentication to a
  repository registered without it needs both `rest_username` and `rest_password`.
  `credentials.rest_password` reports the secret status. Managed secret files follow the
  existing lifecycle (`<id>.rest-password.<nonce>`, removed on replace and delete).
- Plain `http` is allowed, because `rest-server` defaults to it on trusted networks and in
  tests. The UI hint recommends `https`.
- Not in scope: a custom CA certificate or client certificate (`http-cacert`,
  `http-tls-client-cert`). Rustic supports them as options, but they need path validation
  and UI. The system trust store is used. This is the first follow-up if self-signed
  `rest-server --tls` setups are requested.
- The backend model stays as it is: a closed `BackendKind` enum plus one `Option<…Options>`
  per kind. With three backends this costs little. Before a fourth backend, consider a tagged
  `#[serde(tag = "backend")]` enum. That changes the config format and needs its own ADR and a
  migration.

## Consequences

- REST repositories get every feature (backup, browse, restore, retention, prune, check) with
  no REST-specific code outside the engine's location mapping. Cancellation, the snapshot
  write guard and panic containment apply unchanged, because `GuardedBackend` wraps whichever
  backend Rustic returns (ADR 0003).
- Like opendal, the REST backend panics if entered from a Tokio worker. The existing rule
  (engine calls only on blocking workers) already covers it.
- Wrong REST credentials are reported as `backend` errors and retried with backoff, not as
  `credentials`. The message carries the HTTP status (401).
- An `--append-only` server rejects deletes, so retention and prune fail there. Mark such
  repositories `shared` (no scheduled cleanup) and run maintenance on the server side.

## Evidence

- `engine::location::tests`: percent-encoding of credentials, rejected URL shapes, redaction.
- `domain::tests::rest_locations_normalize_and_validate`: location normalization and validation.
- `tests/engine.rs` `rest_*` (`#[ignore]`, `scripts/rest-test.sh`): full round trip
  (backup, browse, restore, scoped retention, prune, full check) against `rest-server` with
  authentication and a password full of URL-special characters. Wrong credentials give a
  `Backend` error that names HTTP 401 and does not contain the password.
  `engine_errors_never_carry_url_credentials` covers the redaction.
- `tests/api.rs` `rest_repository_credentials`: validation, location aliasing, and the REST
  secret lifecycle (create, rotate, remove, add back). No secret value is ever returned or
  written to the config file. `rest_repository_backup` (`#[ignore]`): register, initialize,
  back up and test through the API against `rest-server`.
- `scripts/restic-compat.sh` with `BM_TEST_REST_URL` set: official Restic ⇄ embedded Rustic
  over `rest-server` with authentication, both directions, byte-exact.
