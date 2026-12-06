import { describe, expect, it } from 'vitest';
import type { Operation } from './api';
import { REPO_STATUS, explainCategory, waitReason } from './status';

const op = (o: Partial<Operation>): Operation => ({
  id: crypto.randomUUID(),
  attempt: 1,
  max_attempts: 3,
  cancel_requested: false,
  created_at: '2026-12-05T00:00:00Z',
  kind: 'backup',
  params: {},
  repository_id: 'r1',
  state: 'queued',
  ...o,
});
const name = (id: string) => (id === 'r1' ? 'NAS' : id);

describe('status vocabulary', () => {
  it('only healthy repository storage is shown as ok', () => {
    for (const [k, v] of Object.entries(REPO_STATUS)) expect(v.tone === 'ok').toBe(k === 'healthy');
  });
  it('explains categories in words', () => {
    expect(explainCategory('credentials')).toMatch(/password/);
    expect(explainCategory('something_new')).toBe('Error: something new.');
    expect(explainCategory(null)).toBe('');
  });
});

describe('waitReason', () => {
  it('names a maintenance blocker on the same repository', () => {
    const waiting = op({});
    const check = op({ kind: 'check', state: 'running' });
    expect(waitReason(waiting, [waiting, check], name)).toBe(
      'Waiting for integrity check on NAS to finish.',
    );
  });
  it('explains exclusive operations waiting for running work', () => {
    const prune = op({ kind: 'prune' });
    const backup = op({ state: 'running', source_id: 's' });
    expect(waitReason(prune, [prune, backup], name)).toMatch(/1 running operation on NAS/);
  });
  it('explains retries and concurrency limits', () => {
    expect(waitReason(op({ state: 'retry_wait', attempt: 1 }), [], name)).toBe(
      'Attempt 2 of 3 after a failure.',
    );
    const other = op({ state: 'running', repository_id: 'r2' });
    expect(waitReason(op({}), [other], name)).toMatch(/free slot/);
    expect(waitReason(op({}), [], name)).toBe('Waiting to start.');
  });
});
