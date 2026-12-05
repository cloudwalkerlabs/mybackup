// Loads data for a page and reloads it when live events report changes.
import { ApiError } from './api';

export class Loader<T> {
  data = $state<T | undefined>(undefined);
  error = $state<ApiError | null>(null);
  loading = $state(true);
  private seq = 0;

  constructor(private fetcher: () => Promise<T>) {}

  /** Reloads; earlier in-flight loads are discarded. Keeps showing old data meanwhile. */
  async reload() {
    const mine = ++this.seq;
    this.loading = true;
    try {
      const d = await this.fetcher();
      if (mine === this.seq) {
        this.data = d;
        this.error = null;
      }
    } catch (e) {
      if (mine === this.seq) this.error = toApiError(e);
    } finally {
      if (mine === this.seq) this.loading = false;
    }
  }
}

export function toApiError(e: unknown): ApiError {
  if (e instanceof ApiError) return e;
  return new ApiError(0, { detail: e instanceof Error ? e.message : String(e) });
}
