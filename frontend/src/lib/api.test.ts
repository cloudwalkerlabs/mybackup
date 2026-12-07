import { afterEach, describe, expect, it, vi } from 'vitest';
import { newKey } from './api';

const UUID_V4_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

describe('newKey', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('uses crypto.randomUUID when available', () => {
    const key = newKey();
    expect(key).toMatch(UUID_V4_RE);
  });

  it('falls back to crypto.getRandomValues when randomUUID is missing', () => {
    const getRandomValues = globalThis.crypto.getRandomValues.bind(globalThis.crypto);
    vi.stubGlobal('crypto', { getRandomValues });

    const a = newKey();
    const b = newKey();
    expect(a).toMatch(UUID_V4_RE);
    expect(b).toMatch(UUID_V4_RE);
    expect(a).not.toBe(b);
  });

  it('falls back to Math.random when crypto is unavailable', () => {
    vi.stubGlobal('crypto', undefined);

    const key = newKey();
    expect(key).toMatch(UUID_V4_RE);
  });
});
