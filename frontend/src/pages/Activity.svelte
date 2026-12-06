<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import Badge from '../components/Badge.svelte';
  import ErrorBox from '../components/ErrorBox.svelte';
  import Loading from '../components/Loading.svelte';
  import Time from '../components/Time.svelte';
  import { get, q, type Operation } from '../lib/api';
  import { backUpNow, cancelOperation } from '../lib/actions';
  import { app } from '../lib/app.svelte';
  import { live } from '../lib/events.svelte';
  import { bytes, count } from '../lib/format';
  import { KIND_ICON } from '../lib/icons';
  import { Loader, toApiError } from '../lib/load.svelte';
  import { router } from '../lib/router.svelte';
  import {
    ACTIVE,
    KIND_LABEL,
    OP_STATE,
    explainCategory,
    isActive,
    waitReason,
  } from '../lib/status';

  type Filter = 'active' | 'problems' | 'all';
  const FILTERS: { key: Filter; label: string }[] = [
    { key: 'active', label: 'In progress' },
    { key: 'problems', label: 'Problems' },
    { key: 'all', label: 'All' },
  ];

  let filter = $state<Filter>((router.route.query.get('show') as Filter) || 'all');
  let pages = $state(1);
  let message = $state('');

  type Page = { items: Operation[]; next_cursor?: string | null };
  async function fetchStates(states: string[], limit: number) {
    const all = await Promise.all(
      states.map((s) => get<Page>(`/operations${q({ state: s, limit: 200 })}`)),
    );
    return all
      .flatMap((p) => p.items)
      .sort((a, b) => b.created_at.localeCompare(a.created_at))
      .slice(0, limit);
  }

  // Active operations are always loaded: wait reasons depend on what else is running.
  const active = new Loader(() => fetchStates(ACTIVE, 400));
  const list = new Loader(async () => {
    if (filter === 'active') return { items: [] as Operation[], next: null };
    if (filter === 'problems')
      return { items: await fetchStates(['failed', 'interrupted'], 50 * pages), next: null };
    let items: Operation[] = [];
    let cursor: string | null | undefined;
    for (let i = 0; i < pages; i++) {
      const p = await get<Page>(`/operations${q({ limit: 50, cursor })}`);
      items = items.concat(p.items);
      cursor = p.next_cursor;
      if (!cursor) break;
    }
    return { items, next: cursor ?? null };
  });

  $effect(() => {
    void live.changes;
    void filter;
    void pages;
    void active.reload();
    void list.reload();
  });

  const shown = $derived(filter === 'active' ? (active.data ?? []) : (list.data?.items ?? []));

  function choose(f: Filter) {
    if (f !== filter) list.data = undefined;
    filter = f;
    pages = 1;
    history.replaceState(null, '', f === 'all' ? '/activity' : `/activity?show=${f}`);
  }

  async function act(fn: () => Promise<unknown>, ok: string) {
    try {
      await fn();
      message = ok;
      live.bump();
    } catch (e) {
      message = toApiError(e).message;
    }
  }

  function title(op: Operation) {
    const repo = app.repoName(op.repository_id);
    if (op.kind === 'backup') return `Backup of ${app.sourceName(op.source_id)} to ${repo}`;
    if (op.kind === 'restore') return `Restore from ${repo}`;
    return `${KIND_LABEL[op.kind]} of ${repo}`;
  }

  function summary(op: Operation) {
    const r = op.result;
    if (!r) return '';
    if (op.kind === 'backup' && r.bytes_processed != null)
      return `${bytes(r.bytes_processed)} read, ${bytes(r.bytes_added)} new${r.item_errors ? `, ${count(r.item_errors, 'unreadable item')}` : ''}`;
    if (r.restore)
      return `${count(r.restore.files_restored, 'file')} restored (${bytes(r.restore.bytes_restored)})`;
    if (r.forget)
      return `${count(r.forget.removed.length, 'snapshot')} removed, ${r.forget.kept} kept`;
    if (r.prune)
      return `${bytes(r.prune.bytes_unused)} unused, ${count(r.prune.packs_marked, 'pack')} marked for deletion`;
    if (op.kind === 'check') return `Checked ${r.check_depth ?? 'metadata'}`;
    return '';
  }
</script>

<svelte:head><title>Activity · Backups</title></svelte:head>

<div class="page-head">
  <h1>Activity</h1>
  <div class="row" role="group" aria-label="Show">
    {#each FILTERS as f (f.key)}
      <button
        class:primary={filter === f.key}
        aria-pressed={filter === f.key}
        onclick={() => choose(f.key)}
        >{f.label}{#if f.key === 'active' && active.data?.length}
          ({active.data.length}){/if}</button
      >
    {/each}
  </div>
</div>

{#if message}<div class="notice info" role="status">{message}</div>{/if}
<ErrorBox error={list.error ?? active.error} title="Activity could not be loaded." />

{#if (filter === 'active' ? active.data : list.data) === undefined}
  <Loading />
{:else if shown.length === 0}
  <div class="card empty">
    <p>
      {filter === 'active'
        ? 'Nothing is running or waiting.'
        : filter === 'problems'
          ? 'No failed operations.'
          : 'No activity yet.'}
    </p>
  </div>
{:else}
  <ul class="ops">
    {#each shown as op (op.id)}
      {@const p = live.progress[op.id] ?? op.progress}
      <li class="card">
        <div class="row spread">
          <h2 class="op-title"><Icon name={KIND_ICON[op.kind]} />{title(op)}</h2>
          <Badge tone={OP_STATE[op.state].tone} label={OP_STATE[op.state].label} />
        </div>
        <p class="small muted">
          {op.params.scheduled_for ? 'Scheduled' : 'Requested'}
          <Time at={op.created_at} />
          {#if op.started_at}· started <Time at={op.started_at} />{/if}
          {#if op.finished_at}· finished <Time at={op.finished_at} />{/if}
          {#if op.attempt > 1}· attempt {op.attempt} of {op.max_attempts}{/if}
        </p>
        {#if isActive(op.state) && op.state !== 'running'}
          <p>{waitReason(op, active.data ?? [], app.repoName)}</p>
        {/if}
        {#if op.state === 'running' && p}
          <progress
            max={p.total || undefined}
            value={p.total ? p.done : undefined}
            aria-label="Progress"
          ></progress>
          <p class="small muted">
            {p.phase}{#if p.total}: {bytes(p.done)} of {bytes(p.total)}{/if}{#if p.uploaded_bytes}
              · {bytes(p.uploaded_bytes)} uploaded{/if}
          </p>
        {/if}
        {#if op.error}
          <p class="explain">{explainCategory(op.error.category)}</p>
        {:else if summary(op)}
          <p class="small">{summary(op)}</p>
        {/if}
        {#if op.result?.item_errors}
          <p class="explain">
            Some files could not be read; this copy is incomplete. See the server log for the paths.
          </p>
        {/if}
        <div class="row">
          {#if isActive(op.state) && op.state !== 'cancel_requested'}
            <button onclick={() => act(() => cancelOperation(op.id), 'Cancellation requested.')}
              ><Icon name="x" />Cancel</button
            >
          {/if}
          {#if op.kind === 'backup' && op.source_id && ['failed', 'interrupted'].includes(op.state)}
            <button
              onclick={() =>
                act(() => backUpNow(op.source_id!, [op.repository_id]), 'Backup queued again.')}
              ><Icon name="rotate-ccw" />Retry</button
            >
          {/if}
          {#if op.source_id}<a href="/sources/{op.source_id}">Source</a>{/if}
          <a href="/repositories/{op.repository_id}">Repository</a>
          {#if op.snapshot_id}
            <a href="/browse?repository={op.repository_id}&snapshot={op.snapshot_id}">Snapshot</a>
          {/if}
        </div>
        <details>
          <summary>Details</summary>
          {#if op.error}
            <p><strong>{op.error.category}</strong>: {op.error.message}</p>
            {#if op.error.detail}<pre>{op.error.detail}</pre>{/if}
          {/if}
          <dl class="facts small">
            <dt>Operation</dt>
            <dd class="mono">{op.id}</dd>
            {#if op.run_id}<dt>Run</dt>
              <dd class="mono">{op.run_id}</dd>{/if}
            {#if op.snapshot_id}<dt>Snapshot</dt>
              <dd class="mono">{op.snapshot_id}</dd>{/if}
            {#if op.config_revision}<dt>Config revision</dt>
              <dd class="mono">{op.config_revision}</dd>{/if}
            {#if op.reconciled}<dt>Reconciled</dt>
              <dd>Outcome determined after a restart</dd>{/if}
          </dl>
        </details>
      </li>
    {/each}
  </ul>
  {#if filter === 'all' && list.data?.next}
    <button onclick={() => pages++} disabled={list.loading}>Show more</button>
  {/if}
{/if}

<style>
  .ops {
    list-style: none;
    padding: 0;
    margin: 0;
  }

  .ops li + li {
    margin-top: 0.75rem;
  }

  .op-title {
    display: flex;
    align-items: center;
    gap: 0.45rem;
    font-size: 1rem;
    margin: 0;
  }

  .op-title :global(.icon) {
    color: var(--muted);
  }

  .explain {
    background: var(--bad-bg);
    color: var(--bad);
    padding: 0.4rem 0.6rem;
    border-radius: 6px;
    font-size: 0.9rem;
  }

  details {
    margin-top: 0.5rem;
  }
</style>
