import { describe, expect, it } from 'vitest';
import {
  bytes,
  describeCron,
  describeRetention,
  duration,
  parseDuration,
  relative,
} from './format';

describe('bytes', () => {
  it('uses binary units', () => {
    expect(bytes(0)).toBe('0 B');
    expect(bytes(1023)).toBe('1023 B');
    expect(bytes(1536)).toBe('1.5 KiB');
    expect(bytes(5 * 1024 ** 3)).toBe('5.0 GiB');
    expect(bytes(300 * 1024 ** 2)).toBe('300 MiB');
    expect(bytes(null)).toBe('—');
  });
});

describe('relative time', () => {
  const now = Date.parse('2026-12-05T12:00:00Z');
  it('describes past and future', () => {
    expect(relative('2026-12-05T11:59:50Z', now)).toBe('just now');
    expect(relative('2026-12-05T11:00:00Z', now)).toBe('1 hour ago');
    expect(relative('2026-12-05T15:30:00Z', now)).toBe('in 3 hours');
    expect(relative('2026-12-01T12:00:00Z', now)).toBe('4 days ago');
    expect(relative(null, now)).toBe('never');
  });
  it('durations round down', () => {
    expect(duration(59)).toBe('59 seconds');
    expect(duration(61)).toBe('1 minute');
    expect(duration(47 * 3600)).toBe('47 hours');
    expect(duration(49 * 3600)).toBe('2 days');
  });
});

describe('parseDuration', () => {
  it('parses API duration strings', () => {
    expect(parseDuration('30h')).toBe(30 * 3600);
    expect(parseDuration('1h 30m')).toBe(5400);
    expect(parseDuration('7d')).toBe(7 * 86400);
    expect(parseDuration('soon')).toBeNull();
    expect(parseDuration('')).toBeNull();
  });
});

describe('describeCron', () => {
  it('describes the presets', () => {
    expect(describeCron('0 2 * * *')).toBe('Daily at 02:00');
    expect(describeCron('15 * * * *')).toBe('Every hour at :15');
    expect(describeCron('0 */6 * * *')).toBe('Every 6 hours at :00');
    expect(describeCron('30 3 * * 0')).toBe('Weekly on Sunday at 03:30');
    expect(describeCron('0 4 1 * *')).toBe('Monthly on day 1 at 04:00');
  });
  it('falls back to the expression', () => {
    expect(describeCron('0 2 * 1 *')).toBe('0 2 * 1 *');
    expect(describeCron('0 2,14 * * *')).toBe('0 2,14 * * *');
    expect(describeCron(null)).toBe('Manual only');
  });
});

describe('describeRetention', () => {
  it('lists rules in order', () => {
    expect(describeRetention({ daily: 7, weekly: 4, monthly: 6 })).toBe(
      'Keep 7 daily, 4 weekly, 6 monthly',
    );
    expect(describeRetention({ last: 3 })).toBe('Keep last 3');
    expect(describeRetention({})).toBe('Keep everything');
  });
});
