<script lang="ts">
  import type { Operation, Source, SourceHealth } from '../lib/api';
  import { backUpNow } from '../lib/actions';
  import { live } from '../lib/events.svelte';
  import { toApiError } from '../lib/load.svelte';
  import { STATUS } from '../lib/status';
  import Badge from './Badge.svelte';
  import Time from './Time.svelte';

  // Deliberately brief: is it backed up, and when is the next one. Details live on the
  // source page (ADR 0011).
  let {
    source,
    health,
    active,
  }: { source: Source; health: SourceHealth | undefined; active: Operation[] } = $props();

  let message = $state('');
  let failed = $state(false);
  let busy = $state(false);

  const status = $derived(health?.status ?? (source.enabled === false ? 'disabled' : 'unknown'));
  const dests = $derived(health?.destinations ?? []);
  const required = $derived(dests.filter((d) => d.status !== 'disabled').length);
  const attention = $derived(required - dests.filter((d) => d.status === 'healthy').length);
  const running = $derived(active.find((o) => o.state === 'running'));
  const progress = $derived(running ? (live.progress[running.id] ?? running.progress) : null);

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
</script>

<article class="card source" aria-labelledby="src-{source.id}">
  <div class="row spread">
    <h2 id="src-{source.id}"><a href="/sources/{source.id}">{source.name}</a></h2>
    <Badge tone={STATUS[status].tone} label={STATUS[status].label} />
  </div>

  {#if running}
    <p class="line">Backing up…</p>
    <progress
      max={progress?.total || undefined}
      value={progress?.total ? progress.done : undefined}
      aria-label="Backup progress of {source.name}"
    ></progress>
  {:else if active.length}
    <p class="line">Backup waiting to start.</p>
  {:else}
    <p class="line">
      {#if status === 'unprotected'}
        <span class="bad-text">{health?.reasons[0]?.message ?? 'Not backed up.'}</span>
      {:else}
        Last backed up <Time at={health?.last_success_at} />
        {#if status === 'degraded' && attention > 0}
          <span class="warn-text"
            >· {attention} of {required} copies {attention === 1 ? 'needs' : 'need'} attention</span
          >
        {:else if health?.next_due_at}
          · next <Time at={health.next_due_at} />
        {/if}
      {/if}
    </p>
  {/if}

  {#if message}
    <p class="small" class:bad-text={failed} role="status">{message}</p>
  {/if}

  <div class="row actions">
    <button
      class="primary"
      onclick={run}
      disabled={busy || source.enabled === false || !dests.length}
      aria-label="Back up {source.name} now">Back up now</button
    >
    <a class="button" href="/browse?source={source.id}" aria-label="Browse backups of {source.name}"
      >Browse backups</a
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

  .line {
    margin: 0.5rem 0 0;
    color: var(--muted);
  }

  progress {
    margin-top: 0.4rem;
  }

  .actions {
    margin-top: 0.9rem;
  }

  .warn-text {
    color: var(--warn);
  }

  :global(.bad-text) {
    color: var(--bad);
  }
</style>
