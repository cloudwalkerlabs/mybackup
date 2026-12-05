<script lang="ts">
  import type { Operation, Source, SourceHealth } from '../lib/api';
  import { backUpNow } from '../lib/actions';
  import { app } from '../lib/app.svelte';
  import { live } from '../lib/events.svelte';
  import { bytes } from '../lib/format';
  import { toApiError } from '../lib/load.svelte';
  import { backupStatus } from '../lib/status';
  import Badge from './Badge.svelte';
  import Time from './Time.svelte';

  let {
    source,
    health,
    active,
  }: { source: Source; health: SourceHealth | undefined; active: Operation[] } = $props();

  let message = $state('');
  let failed = $state(false);
  let busy = $state(false);

  const dests = $derived(source.destinations ?? []);

  async function run() {
    busy = true;
    try {
      message = await backUpNow(source.id);
      failed = false;
      live.bump();
    } catch (e) {
      message = toApiError(e).message;
      failed = true;
    } finally {
      busy = false;
    }
  }

  const progressOf = (repo: string) => {
    const op = active.find((o) => o.repository_id === repo);
    return op ? { op, p: live.progress[op.id] ?? op.progress } : undefined;
  };
</script>

<article class="card source" aria-labelledby="src-{source.id}">
  <h2 id="src-{source.id}"><a href="/sources/{source.id}">{source.name}</a></h2>
  <p class="paths mono small">{source.paths.join(', ')}</p>

  {#if dests.length}
    <ul class="dests" aria-label="Repositories">
      {#each dests as dest (dest.repository_id)}
        {@const d = health?.destinations.find((x) => x.repository_id === dest.repository_id)}
        {@const name = d?.repository_name ?? app.repoName(dest.repository_id)}
        {@const prog = progressOf(dest.repository_id)}
        {@const badge = d && backupStatus(d)}
        <li>
          <div class="row spread">
            <span>{name}</span>
            {#if badge}<Badge tone={badge.tone} label={badge.label} />{/if}
          </div>
          {#if d}
            <div class="stats small muted">
              <span>
                Last backup <Time
                  at={d.last_success_at}
                />{#if d.last_success_bytes_processed != null}
                  · {bytes(d.last_success_bytes_processed)} scanned{/if}
              </span>
              {#if d.next_due_at}
                <span>Next <Time at={d.next_due_at} /></span>
              {:else if d.status !== 'disabled' && !dest.cron}
                <span>Manual only</span>
              {/if}
            </div>
          {/if}
          {#if prog?.p && prog.op.state === 'running'}
            <progress
              max={prog.p.total || undefined}
              value={prog.p.total ? prog.p.done : undefined}
              aria-label="Backup progress to {name}"
            ></progress>
          {/if}
        </li>
      {/each}
    </ul>
  {:else}
    <p class="muted">No repositories configured.</p>
  {/if}

  {#if message}
    <p class="small" class:bad-text={failed} role="status">{message}</p>
  {/if}

  <div class="row actions">
    <button
      class="primary"
      onclick={run}
      disabled={busy || source.enabled === false || !dests.some((d) => d.enabled !== false)}
      aria-label="Back up {source.name} now">Back up now</button
    >
    <a class="button" href="/browse?source={source.id}" aria-label="Browse backups of {source.name}"
      >Browse backups</a
    >
    <a class="button" href="/sources/{source.id}" aria-label="Settings of {source.name}"
      >{app.readOnly ? 'Details' : 'Settings'}</a
    >
  </div>
</article>

<style>
  .source h2 {
    margin: 0;
    font-size: 1.1rem;
  }

  .source h2 a {
    color: inherit;
    text-decoration: none;
  }

  .source h2 a:hover {
    text-decoration: underline;
  }

  .paths {
    margin: 0.25rem 0 0.75rem;
    color: var(--muted);
  }

  .stats {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    gap: 0.1rem 0.75rem;
    margin-top: 0.2rem;
  }

  .dests {
    list-style: none;
    padding: 0;
    margin: 0 0 0.75rem;
    border: 1px solid var(--border);
    border-radius: 6px;
  }

  .dests li {
    padding: 0.5rem 0.75rem;
  }

  .dests li + li {
    border-top: 1px solid var(--border);
  }

  .actions {
    margin-top: 0.9rem;
  }

  :global(.bad-text) {
    color: var(--bad);
  }
</style>
