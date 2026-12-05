import { describe, expect, it } from 'vitest';
import { crumbs, rootToken } from './paths';

const enc = (b: number[]) =>
  btoa(String.fromCharCode(...b))
    .replace(/\+/g, '-')
    .replace(/\//g, '_')
    .replace(/=+$/, '');

describe('crumbs', () => {
  it('splits a path into ancestor tokens', () => {
    const t = enc([...new TextEncoder().encode('/data/apps/db')]);
    const c = crumbs(t);
    expect(c.map((x) => x.name)).toEqual(['/', 'data', 'apps', 'db']);
    expect(c[2]!.token).toBe(enc([...new TextEncoder().encode('/data/apps')]));
    expect(c[3]!.token).toBe(t);
  });
  it('keeps non-UTF-8 names lossless in tokens', () => {
    const raw = [0x2f, 0x64, 0x2f, 0x66, 0xff, 0x6f];
    const c = crumbs(enc(raw));
    expect(c[2]!.name).toBe('f�o');
    expect(c[2]!.token).toBe(enc(raw));
  });
  it('root', () => {
    expect(crumbs(null)).toEqual([{ name: '/', token: rootToken() }]);
    expect(rootToken()).toBe('Lw');
  });
});
