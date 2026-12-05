// Actions shared by several pages.
import { newKey, post, type Schemas } from './api';

/** Queues a backup of a source (all enabled destinations, or the given repositories). */
export async function backUpNow(sourceId: string, destinations?: string[]): Promise<string> {
  const r = await post<Schemas['RunAccepted']>(
    `/sources/${sourceId}/runs`,
    destinations ? { destinations } : {},
    { idempotencyKey: newKey() },
  );
  return r.disposition === 'coalesced'
    ? 'A backup was already waiting; it will include this request.'
    : 'Backup queued.';
}

export const cancelOperation = (id: string) => post(`/operations/${id}/cancel`);
export const cancelRun = (id: string) => post(`/runs/${id}/cancel`);
