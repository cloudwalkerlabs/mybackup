import { describe, expect, it } from 'vitest';
import { fromCron, toCron } from './schedule';

describe('schedule presets', () => {
  it('round-trips presets', () => {
    for (const c of ['0 2 * * *', '30 23 * * 5', '15 * * * *', '0 */6 * * *']) {
      expect(toCron(fromCron(c))).toBe(c);
    }
  });
  it('keeps anything else as a custom expression', () => {
    const s = fromCron('0 2 1-7 * 1');
    expect(s.preset).toBe('custom');
    expect(toCron(s)).toBe('0 2 1-7 * 1');
  });
  it('manual means no cron', () => {
    expect(fromCron(null).preset).toBe('manual');
    expect(toCron(fromCron(null))).toBeNull();
  });
});
