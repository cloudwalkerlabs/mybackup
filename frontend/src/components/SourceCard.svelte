<script lang="ts">
  import type { Operation, Source, SourceHealth } from '../lib/api';
  import { backUpNow } from '../lib/actions';
  import { app } from '../lib/app.svelte';
  import { live } from '../lib/events.svelte';
  import { describeCron } from '../lib/format';
  import { toApiError } from '../lib/load.svelte';
  import { OP_STATE, STATUS } from '../lib/status';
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

  const status = $derived(health?.status ?? (source.enabled === false ? 'disabled' : 'unknown'));
  const dests = $derived(health?.destinations ?? []);
  const current = $derived(dests.filter((d) => d.status === 'healthy').length);
  const required = $derived(dests.filter((d) => d.status !== 'disabled').length);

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
  <div class="row spread">
    <h2 id="src-{source.id}"><a href="/sources/{source.id}">{source.name}</a></h2>
    <Badge tone={STATUS[status].tone} label={STATUS[status].label} />
  </div>
  <p class="paths mono small">{source.paths.join(', ')}</p>

  {#if status === 'degraded' && required > 0}
    <p class="partial">
      <strong>{current} of {required} copies {current === 1 ? 'is' : 'are'} current.</strong>
    </p>
  {:else if status === 'unprotected'}
    <p class="partial bad">
      <strong>Not protected.</strong>
      {health?.reasons.map((r) => r.message).join('; ')}
    </p>
  {/if}

  {#if dests.length}
    <ul class="dests" aria-label="Copies">
      {#each dests as d (d.repository_id)}
        {@const prog = progressOf(d.repository_id)}
        <li>
          <div class="row spread">
            <span>{d.repository_name}</span>
            {#if prog}
              <Badge tone={OP_STATE[prog.op.state].tone} label={OP_STATE[prog.op.state].label} />
            {:else}
              <Badge tone={STATUS[d.status].tone} label={STATUS[d.status].label} />
            {/if}
          </div>
          <div class="small muted">
            Last copy <Time at={d.last_success_at} />{#if d.last_attempt_state === 'failed'}
              &nbsp;· <span class="bad-text">last attempt failed</span>{/if}
          </div>
          {#if prog?.p && prog.op.state === 'running'}
            <progress
              max={prog.p.total || undefined}
              value={prog.p.total ? prog.p.done : undefined}
              aria-label="Backup progress to {d.repository_name}"
            ></progress>
          {/if}
        </li>
      {/each}
    </ul>
  {:else}
    <p class="muted">No destinations: add where copies should be kept.</p>
  {/if}

  <dl class="facts small">
    <dt>Last successful backup</dt>
    <dd><Time at={health?.last_success_at} /></dd>
    <dt>Schedule</dt>
    <dd>
      {describeCron(source.cron)}{#if health?.next_due_at}
        &nbsp;· next <Time at={health.next_due_at} />{/if}
    </dd>
  </dl>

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

  .partial {
    background: var(--warn-bg);
    color: var(--warn);
    padding: 0.5rem 0.75rem;
    border-radius: 6px;
    font-size: 0.9rem;
  }

  .partial.bad {
    background: var(--bad-bg);
    color: var(--bad);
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
