// Human-readable formatting. Pure functions, unit tested in format.test.ts.

const UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];

export function bytes(n: number | null | undefined): string {
  if (n === null || n === undefined || !Number.isFinite(n)) return '—';
  let v = n;
  let i = 0;
  while (Math.abs(v) >= 1024 && i < UNITS.length - 1) {
    v /= 1024;
    i++;
  }
  return `${i === 0 ? v : v.toFixed(v < 10 ? 1 : 0)} ${UNITS[i]}`;
}

export function count(n: number | null | undefined, one: string, many = `${one}s`): string {
  const v = n ?? 0;
  return `${v.toLocaleString('en')} ${v === 1 ? one : many}`;
}

/** "3 minutes", "2 hours", "5 days" (whole units, rounded down). */
export function duration(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  if (s < 60) return count(s, 'second');
  const m = Math.floor(s / 60);
  if (m < 60) return count(m, 'minute');
  const h = Math.floor(m / 60);
  if (h < 48) return count(h, 'hour');
  return count(Math.floor(h / 24), 'day');
}

/** Relative to `now`: "just now", "5 minutes ago", "in 3 hours". */
export function relative(iso: string | null | undefined, now = Date.now()): string {
  if (!iso) return 'never';
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return '—';
  const d = (t - now) / 1000;
  if (Math.abs(d) < 45) return 'just now';
  return d < 0 ? `${duration(-d)} ago` : `in ${duration(d)}`;
}

/** Local date and time, e.g. "5 Dec 2026, 14:03". */
export function dateTime(iso: string | null | undefined): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '—';
  return d.toLocaleString(undefined, {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  });
}

/** Parses the API's duration strings ("30h", "7d", "90m", "1h30m"). Returns seconds. */
export function parseDuration(s: string): number | null {
  const re = /\s*(\d+)\s*(s|m|h|d|w)/gy;
  const mult: Record<string, number> = { s: 1, m: 60, h: 3600, d: 86400, w: 604800 };
  const t = s.trim();
  if (!t) return null;
  let total = 0;
  let pos = 0;
  re.lastIndex = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(t))) {
    total += Number(m[1]) * mult[m[2]!]!;
    pos = re.lastIndex;
  }
  return pos === t.length ? total : null;
}

const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];

const pad = (n: number) => String(n).padStart(2, '0');

/**
 * Describes the common five-field cron shapes in words; anything else is shown as is.
 * Matches the presets offered by the UI.
 */
export function describeCron(expr: string | null | undefined): string {
  if (!expr) return 'Manual only';
  const f = expr.trim().split(/\s+/);
  if (f.length !== 5) return expr;
  const [min, hour, dom, mon, dow] = f as [string, string, string, string, string];
  const num = (s: string) => (/^\d+$/.test(s) ? Number(s) : null);
  const mi = num(min);
  const h = num(hour);
  if (mi !== null && hour === '*' && dom === '*' && mon === '*' && dow === '*')
    return `Every hour at :${pad(mi)}`;
  const step = /^\*\/(\d+)$/.exec(hour);
  if (mi !== null && step && dom === '*' && mon === '*' && dow === '*')
    return `Every ${step[1]} hours at :${pad(mi)}`;
  if (mi === null || h === null || mon !== '*') return expr;
  const at = `${pad(h)}:${pad(mi)}`;
  if (dom === '*' && dow === '*') return `Daily at ${at}`;
  const d = num(dow);
  if (dom === '*' && d !== null && d <= 7) return `Weekly on ${DAYS[d % 7]} at ${at}`;
  const dm = num(dom);
  if (dm !== null && dow === '*') return `Monthly on day ${dm} at ${at}`;
  return expr;
}

export const RETENTION_KEYS = ['last', 'hourly', 'daily', 'weekly', 'monthly', 'yearly'] as const;
export type RetentionKey = (typeof RETENTION_KEYS)[number];

export function describeRetention(r: Partial<Record<RetentionKey, number | null>>): string {
  const parts = RETENTION_KEYS.filter((k) => r[k]).map((k) =>
    k === 'last' ? `last ${r[k]}` : `${r[k]} ${k}`,
  );
  return parts.length ? `Keep ${parts.join(', ')}` : 'Keep everything';
}

/** Short snapshot id for display; the full id is always used in requests. */
export const shortId = (id: string) => id.slice(0, 8);
