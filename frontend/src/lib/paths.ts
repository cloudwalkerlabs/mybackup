// Snapshot path tokens are base64url (no padding) of the raw path bytes, so ancestors can
// be derived without losing non-UTF-8 names. Unit tested.

function fromB64url(t: string): Uint8Array {
  const b64 = t.replace(/-/g, '+').replace(/_/g, '/');
  const bin = atob(b64 + '='.repeat((4 - (b64.length % 4)) % 4));
  return Uint8Array.from(bin, (c) => c.charCodeAt(0));
}

function toB64url(b: Uint8Array): string {
  let bin = '';
  for (const x of b) bin += String.fromCharCode(x);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

const decoder = new TextDecoder('utf-8', { fatal: false });

export interface Crumb {
  /** Display name (invalid UTF-8 shown as U+FFFD). */
  name: string;
  token: string;
}

/** Root first, then each ancestor directory, ending with the path itself. */
export function crumbs(token: string | null | undefined): Crumb[] {
  const root: Crumb = { name: '/', token: toB64url(new TextEncoder().encode('/')) };
  if (!token) return [root];
  const bytes = fromB64url(token);
  const out = [root];
  let start = 1;
  for (let i = 1; i <= bytes.length; i++) {
    if (i === bytes.length || bytes[i] === 0x2f) {
      if (i > start) {
        out.push({
          name: decoder.decode(bytes.slice(start, i)),
          token: toB64url(bytes.slice(0, i)),
        });
      }
      start = i + 1;
    }
  }
  return out;
}

export const rootToken = () => crumbs(null)[0]!.token;
