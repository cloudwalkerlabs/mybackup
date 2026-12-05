// Data most pages need: server info, repository names and overall health.
import { get, type Health, type Info, type RepositoryView } from './api';
import { Loader } from './load.svelte';

class AppData {
  info = new Loader(() => get<Info>('/info'));
  repositories = new Loader(() =>
    get<{ items: RepositoryView[] }>('/repositories').then((r) => r.items),
  );
  health = new Loader(() => get<Health>('/health', { accept: [503] }));

  repoName = (id: string) =>
    this.repositories.data?.find((r) => r.id === id)?.name ?? 'Unknown repository';
  sourceName = (id: string | null | undefined) =>
    (id && this.health.data?.sources.find((s) => s.source_id === id)?.name) || 'Removed source';

  get readOnly() {
    return this.info.data?.config_read_only ?? false;
  }

  refresh() {
    void this.info.reload();
    void this.repositories.reload();
    void this.health.reload();
  }
}

export const app = new AppData();
