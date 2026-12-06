// Live updates from GET /api/v1/events (server-sent events). Events are best effort: pages
// refetch authoritative REST state when `changes` moves; progress is shown in between.
import { API, type Operation, type Schemas } from './api';

type Progress = Schemas['Progress'];

class Live {
  /** Increments (throttled) whenever an operation or run changed, or a resync is needed. */
  changes = $state(0);
  /** Latest progress per running operation id. */
  progress = $state<Record<string, Progress>>({});
  connected = $state(false);

  private source: EventSource | null = null;
  private pending: ReturnType<typeof setTimeout> | null = null;

  start() {
    if (this.source || typeof EventSource === 'undefined') return;
    const es = new EventSource(`${API}/events`);
    this.source = es;
    es.onopen = () => {
      // Anything may have happened while disconnected.
      if (!this.connected) this.bump();
      this.connected = true;
    };
    es.onerror = () => {
      this.connected = false;
      this.progress = {};
    };
    es.addEventListener('progress', (e) => {
      const d = JSON.parse((e as MessageEvent).data) as {
        operation_id: string;
        progress: Progress;
      };
      this.progress[d.operation_id] = d.progress;
    });
    const changed = (e: Event) => {
      try {
        const op = JSON.parse((e as MessageEvent).data) as Partial<Operation>;
        if (op.id && op.state && !['running', 'cancel_requested'].includes(op.state)) {
          delete this.progress[op.id];
        }
      } catch {
        /* not an operation */
      }
      this.bump();
    };
    es.addEventListener('operation', changed);
    es.addEventListener('run', changed);
    es.addEventListener('resync', () => {
      this.progress = {};
      this.bump();
    });
  }

  /** Coalesces bursts of events into one refetch per 750 ms. */
  bump() {
    if (this.pending) return;
    this.pending = setTimeout(() => {
      this.pending = null;
      this.changes++;
    }, 750);
  }
}

export const live = new Live();
