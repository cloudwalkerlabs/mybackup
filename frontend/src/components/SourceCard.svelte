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
    const op = active.find((o) => o.repository_id === repo && o.state === 'running');
    if (!op) return undefined;
    const backup = (live.progress[op.id] ?? op.progress)?.backup;
    const total = backup?.bytes_total;
    return {
      backup,
      percent:
        backup && total
          ? Math.min(100, Math.floor((backup.bytes_processed / total) * 100))
          : undefined,
    };
  };
</script>

<article class="card source" aria-labelledby="src-{source.id}">
  <h2 id="src-{source.id}"><a href="/sources/{source.id}">{source.name}</a></h2>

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
                  {` · ${bytes(d.last_success_bytes_processed)} scanned`}{/if}
              </span>
              {#if d.next_due_at}
                <span>Next <Time at={d.next_due_at} /></span>
              {:else if d.status !== 'disabled' && !dest.cron}
                <span>Manual only</span>
              {/if}
            </div>
          {/if}
          {#if prog}
            <div class="backup-progress">
              <div class="row spread small">
                <span class="muted">
                  {#if prog.backup?.bytes_total != null}
                    {bytes(prog.backup.bytes_processed)} of {bytes(prog.backup.bytes_total)} processed
                  {:else if prog.backup}
                    {bytes(prog.backup.bytes_processed)} processed
                  {:else}
                    Preparing backup
                  {/if}
                </span>
                {#if prog.percent != null}
                  <strong>{prog.percent}%</strong>
                {:else if prog.backup && prog.backup.bytes_total == null}
                  <span class="muted">Estimating total</span>
                {/if}
              </div>
              <progress max="100" value={prog.percent} aria-label="Backup progress to {name}"
              ></progress>
              {#if prog.backup?.current_files?.length}
                <div class="current-files small">
                  <span class="muted">Reading</span>
                  <ul aria-label="Files being read for {name}">
                    {#each prog.backup.current_files as path, index (index)}
                      <li>{path}</li>
                    {/each}
                  </ul>
                </div>
              {/if}
            </div>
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
  </div>
</article>

<style>
  .source {
    align-self: start;
  }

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

  .stats {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    gap: 0.1rem 0.75rem;
    margin-top: 0.2rem;
  }

  .backup-progress {
    display: grid;
    gap: 0.3rem;
    margin-top: 0.65rem;
    min-width: 0;
  }

  .backup-progress strong {
    color: var(--accent);
    font-variant-numeric: tabular-nums;
  }

  .current-files {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: 0.5rem;
    align-items: baseline;
  }

  .current-files ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }

  .current-files li {
    overflow-wrap: anywhere;
  }

  .dests {
    list-style: none;
    padding: 0;
    margin: 0.5rem 0 0.75rem;
    border: 1px solid var(--border);
    border-radius: 6px;
  }

  .dests > li {
    padding: 0.5rem 0.75rem;
  }

  .dests > li + li {
    border-top: 1px solid var(--border);
  }

  .actions {
    margin-top: 0.9rem;
  }

  :global(.bad-text) {
    color: var(--bad);
  }
</style>
