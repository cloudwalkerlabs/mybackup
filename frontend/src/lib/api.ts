// Thin client for the public /api/v1 (PLAN.md §6). The UI has no other server entry point.
//
// Authentication is HTTP Basic handled by the browser: the page itself is protected, so
// the browser already holds the credentials and sends them with same-origin requests.
// Nothing is stored in localStorage or cookies.
import type { components } from './api-types';

export type Schemas = components['schemas'];
export type Source = Schemas['Source'];
export type Destination = Schemas['Destination'];
export type Retention = Schemas['Retention'];
export type RepositoryView = Schemas['RepositoryView'];
export type Operation = Schemas['Operation'];
export type Run = Schemas['Run'];
export type Health = Schemas['Health'];
export type SourceHealth = Schemas['SourceHealth'];
export type DestinationHealth = Schemas['DestinationHealth'];
export type RepositoryHealth = Schemas['RepositoryHealth'];
export type Status = Schemas['Status'];
export type Info = Schemas['Info'];
export type SnapshotView = Schemas['SnapshotView'];
export type TreeEntry = Schemas['TreeEntry'];
export type TreeListing = Schemas['TreeListing'];
export type Problem = Schemas['Problem'];
export type Issue = Schemas['Issue'];
export type SecretInput = Schemas['SecretInput'];

export const API = '/api/v1';

/** A failed request, carrying the RFC 9457 problem details when the server sent them. */
export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly errors: Issue[];

  constructor(status: number, problem: Partial<Problem> | null) {
    super(problem?.detail ?? problem?.title ?? `request failed (HTTP ${status})`);
    this.status = status;
    this.code = problem?.code ?? (status === 0 ? 'network' : 'http_error');
    this.errors = problem?.errors ?? [];
  }

  /** Message for a single form field (`field` as reported by the API), if any. */
  field(field: string): string | undefined {
    return this.errors.find((e) => e.field === field)?.message;
  }
}

export interface Response<T> {
  data: T;
  status: number;
  etag: string | null;
}

export interface RequestOptions {
  body?: unknown;
  /** Config revision for optimistic concurrency (`If-Match`). */
  ifMatch?: string | null;
  idempotencyKey?: string;
  /** Non-2xx statuses whose JSON body is a normal result (health returns 503). */
  accept?: number[];
  signal?: AbortSignal;
}

export async function request<T>(
  method: string,
  path: string,
  opts: RequestOptions = {},
): Promise<Response<T>> {
  const headers: Record<string, string> = { Accept: 'application/json' };
  if (method !== 'GET' && method !== 'HEAD') {
    // Required by the server's CSRF protection.
    headers['X-Requested-By'] = 'backup-manager-ui';
  }
  if (opts.body !== undefined) headers['Content-Type'] = 'application/json';
  if (opts.ifMatch) headers['If-Match'] = `"${opts.ifMatch}"`;
  if (opts.idempotencyKey) headers['Idempotency-Key'] = opts.idempotencyKey;
  let res: globalThis.Response;
  try {
    res = await fetch(API + path, {
      method,
      headers,
      body: opts.body === undefined ? undefined : JSON.stringify(opts.body),
      credentials: 'same-origin',
      signal: opts.signal,
    });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, { detail: 'The server cannot be reached.' });
  }
  const etag = res.headers.get('ETag')?.replace(/^W\//, '').replace(/"/g, '') ?? null;
  const text = await res.text();
  let json: unknown = null;
  if (text) {
    try {
      json = JSON.parse(text);
    } catch {
      json = null;
    }
  }
  if (!res.ok && !(opts.accept ?? []).includes(res.status)) {
    throw new ApiError(res.status, json as Partial<Problem> | null);
  }
  return { data: json as T, status: res.status, etag };
}

export const get = <T>(path: string, opts?: RequestOptions) =>
  request<T>('GET', path, opts).then((r) => r.data);
export const post = <T>(path: string, body?: unknown, opts?: RequestOptions) =>
  request<T>('POST', path, { ...opts, body: body ?? {} }).then((r) => r.data);
export const patch = <T>(path: string, body: unknown, opts?: RequestOptions) =>
  request<T>('PATCH', path, { ...opts, body }).then((r) => r.data);
export const del = (path: string, opts?: RequestOptions) =>
  request<null>('DELETE', path, opts).then(() => undefined);

export const q = (params: Record<string, string | number | boolean | null | undefined>) => {
  const s = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) if (v !== null && v !== undefined) s.set(k, `${v}`);
  const str = s.toString();
  return str ? `?${str}` : '';
};

/** Generate a UUID v4 key, falling back when `crypto.randomUUID` is unavailable (e.g. non-secure HTTP contexts). */
export const newKey = (): string => {
  const c = globalThis.crypto;
  if (typeof c?.randomUUID === 'function') return c.randomUUID();
  if (typeof c?.getRandomValues === 'function') {
    const bytes = new Uint8Array(16);
    c.getRandomValues(bytes);
    bytes[6] = ((bytes[6] ?? 0) & 0x0f) | 0x40;
    bytes[8] = ((bytes[8] ?? 0) & 0x3f) | 0x80;
    const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
  }
  return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (ch) => {
    const r = (Math.random() * 16) | 0;
    return (ch === 'x' ? r : (r & 0x3) | 0x8).toString(16);
  });
};

/** Download URL for a file in a snapshot (served as an attachment). */
export const fileUrl = (repo: string, snapshot: string, token: string) =>
  `${API}/repositories/${repo}/snapshots/${snapshot}/file${q({ token })}`;
