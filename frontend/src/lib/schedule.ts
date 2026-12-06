// Schedule presets <-> five-field cron expressions. Unit tested.

export const DEFAULT_BACKUP_CRON = '0 2 * * *';

export type Preset = 'manual' | 'hourly' | 'every6h' | 'daily' | 'weekly' | 'custom';

export interface Schedule {
  preset: Preset;
  /** "HH:MM" for daily/weekly. */
  time: string;
  /** 0 = Sunday, for weekly. */
  day: number;
  custom: string;
}

const pad = (n: number) => String(n).padStart(2, '0');

export function toCron(s: Schedule): string | null {
  const [h, m] = (s.time || '02:00').split(':').map(Number) as [number, number];
  switch (s.preset) {
    case 'manual':
      return null;
    case 'hourly':
      return `${m || 0} * * * *`;
    case 'every6h':
      return `${m || 0} */6 * * *`;
    case 'daily':
      return `${m} ${h} * * *`;
    case 'weekly':
      return `${m} ${h} * * ${s.day}`;
    case 'custom':
      return s.custom.trim() || null;
  }
}

export function fromCron(cron: string | null | undefined): Schedule {
  const base: Schedule = { preset: 'daily', time: '02:00', day: 0, custom: cron ?? '' };
  if (!cron) return { ...base, preset: 'manual' };
  const f = cron.trim().split(/\s+/);
  const n = (s: string | undefined) => (s !== undefined && /^\d+$/.test(s) ? Number(s) : null);
  if (f.length === 5) {
    const [mi, hr, dom, mon, dow] = f;
    const m = n(mi);
    const h = n(hr);
    if (m !== null && dom === '*' && mon === '*') {
      if (hr === '*' && dow === '*') return { ...base, preset: 'hourly', time: `00:${pad(m)}` };
      if (hr === '*/6' && dow === '*') return { ...base, preset: 'every6h', time: `00:${pad(m)}` };
      if (h !== null && dow === '*')
        return { ...base, preset: 'daily', time: `${pad(h)}:${pad(m)}` };
      const d = n(dow);
      if (h !== null && d !== null && d <= 6)
        return { ...base, preset: 'weekly', time: `${pad(h)}:${pad(m)}`, day: d };
    }
  }
  return { ...base, preset: 'custom' };
}
