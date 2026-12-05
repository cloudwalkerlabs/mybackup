// Status vocabulary and human-language explanations. Pure, unit tested.
import type { Operation, Schemas, Status } from './api';

export type Tone = 'ok' | 'warn' | 'bad' | 'muted' | 'info';

/** Storage type names: `short` for tables, `long` for detail pages. */
export const BACKEND_LABEL: Record<Schemas['BackendKind'], { short: string; long: string }> = {
  local: { short: 'Local', long: 'Local directory' },
  s3: { short: 'S3', long: 'S3-compatible' },
  rest: { short: 'REST', long: 'Restic REST server' },
};

/** Never green for anything short of fully healthy (PLAN.md §10). */
export const STATUS: Record<Status, { label: string; tone: Tone }> = {
  healthy: { label: 'Backed up', tone: 'ok' },
  degraded: { label: 'Partly backed up', tone: 'warn' },
  unprotected: { label: 'Not backed up', tone: 'bad' },
  unavailable: { label: 'Unavailable', tone: 'bad' },
  unknown: { label: 'No data yet', tone: 'muted' },
  disabled: { label: 'Disabled', tone: 'muted' },
};

/** One copy of a source (a destination); "partly" makes no sense for a single copy. */
export const COPY_STATUS: Record<Status, { label: string; tone: Tone }> = {
  healthy: { label: 'Up to date', tone: 'ok' },
  degraded: { label: 'Needs attention', tone: 'warn' },
  unprotected: { label: 'Not backed up', tone: 'bad' },
  unavailable: { label: 'Unreachable', tone: 'bad' },
  unknown: { label: 'No backups yet', tone: 'muted' },
  disabled: { label: 'Disabled', tone: 'muted' },
};

/** Repository health uses the same states, worded for storage. */
export const REPO_STATUS: Record<Status, { label: string; tone: Tone }> = {
  healthy: { label: 'Healthy', tone: 'ok' },
  degraded: { label: 'Needs attention', tone: 'warn' },
  unprotected: { label: 'Not backed up', tone: 'bad' },
  unavailable: { label: 'Unreachable', tone: 'bad' },
  unknown: { label: 'Not checked yet', tone: 'muted' },
  disabled: { label: 'Disabled', tone: 'muted' },
};

type OpState = Schemas['OpState'];
type RunState = Schemas['RunState'];

export const OP_STATE: Record<OpState, { label: string; tone: Tone }> = {
  queued: { label: 'Waiting', tone: 'info' },
  running: { label: 'Running', tone: 'info' },
  retry_wait: { label: 'Retrying soon', tone: 'warn' },
  cancel_requested: { label: 'Cancelling', tone: 'warn' },
  succeeded: { label: 'Succeeded', tone: 'ok' },
  failed: { label: 'Failed', tone: 'bad' },
  cancelled: { label: 'Cancelled', tone: 'muted' },
  interrupted: { label: 'Interrupted', tone: 'bad' },
};

export const RUN_STATE: Record<RunState, { label: string; tone: Tone }> = {
  queued: { label: 'Waiting', tone: 'info' },
  running: { label: 'Running', tone: 'info' },
  succeeded: { label: 'Succeeded', tone: 'ok' },
  partial: { label: 'Partly failed', tone: 'warn' },
  failed: { label: 'Failed', tone: 'bad' },
  cancelled: { label: 'Cancelled', tone: 'muted' },
  interrupted: { label: 'Interrupted', tone: 'bad' },
};

export const ACTIVE: OpState[] = ['queued', 'running', 'retry_wait', 'cancel_requested'];
export const isActive = (s: OpState) => ACTIVE.includes(s);

export const KIND_LABEL: Record<Schemas['OpKind'], string> = {
  backup: 'Backup',
  init: 'Repository setup',
  check: 'Integrity check',
  restore: 'Restore',
  forget: 'Remove old snapshots',
  prune: 'Free unused space',
};

/** What went wrong and what to do about it, by stable error category. */
const CATEGORY: Record<string, string> = {
  secret_unavailable:
    'The repository password (or storage credentials) could not be read. Check the credentials on the repository page.',
  credentials: 'The repository rejected the password or access key.',
  not_initialized:
    'The repository has not been set up yet. Open the repository and choose "Set up repository".',
  already_initialized: 'A repository already exists at this location; nothing was changed.',
  invalid_config: 'The repository settings are invalid. Review the location and options.',
  backend:
    'The storage could not be reached or returned an error. It will be retried automatically if possible.',
  timeout: 'The storage did not answer in time.',
  identity_changed:
    'A different repository now answers at this location. Backups are paused until this is resolved.',
  identity_conflict:
    'Another configured repository points at the same storage. Remove the duplicate first.',
  integrity: 'The integrity check found problems in the repository.',
  config_removed: 'The source or repository was removed from the configuration.',
  interrupted: 'The service stopped while this was running. Its outcome was reconciled at restart.',
  cancelled: 'Cancelled by request.',
  panicked: 'An internal error stopped this operation. See the server logs.',
  internal: 'An internal error occurred. See the server logs.',
  invalid_request: 'The request was invalid.',
  maintenance_blocked:
    'Maintenance is blocked until an integrity check succeeds (a previous cleanup did not finish).',
  repository_shared: 'Cleanup is disabled for repositories shared with other programs.',
  not_found: 'The snapshot or path was not found.',
  unsupported_node: 'This entry cannot be used for that action.',
  unsafe_snapshot:
    'The snapshot contains entries that cannot be restored safely; nothing was written.',
  conflict: 'Files already exist at the restore target.',
  destination: 'Writing the restored files failed (permissions or disk space).',
};

export function explainCategory(category: string | null | undefined): string {
  if (!category) return '';
  return CATEGORY[category] ?? `Error: ${category.replace(/_/g, ' ')}.`;
}

/** Why a waiting operation has not started, inferred from what is running right now. */
export function waitReason(op: Operation, all: Operation[], repoName: (id: string) => string) {
  if (op.state === 'retry_wait' || (op.state === 'queued' && op.retry_at)) {
    return `Attempt ${op.attempt + 1} of ${op.max_attempts} after a failure.`;
  }
  if (op.state !== 'queued') return '';
  const running = all.filter((o) => o.state === 'running' || o.state === 'cancel_requested');
  const exclusive = ['check', 'forget', 'prune', 'init'];
  const blocker = running.find(
    (o) => o.repository_id === op.repository_id && exclusive.includes(o.kind),
  );
  if (blocker) {
    return `Waiting for ${KIND_LABEL[blocker.kind].toLowerCase()} on ${repoName(op.repository_id)} to finish.`;
  }
  if (exclusive.includes(op.kind)) {
    const busy = running.filter((o) => o.repository_id === op.repository_id).length;
    if (busy) {
      return `Waiting for ${busy} running operation${busy === 1 ? '' : 's'} on ${repoName(op.repository_id)} to finish first.`;
    }
  }
  if (op.source_id && running.some((o) => o.source_id === op.source_id && o.kind === 'backup')) {
    return 'Waiting for other backups of this source (concurrency limit).';
  }
  if (running.length) return 'Waiting for a free slot (concurrency limit).';
  return 'Waiting to start.';
}
