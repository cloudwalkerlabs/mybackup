<script lang="ts">
  import Badge from '../components/Badge.svelte';
  import ErrorBox from '../components/ErrorBox.svelte';
  import Loading from '../components/Loading.svelte';
  import SourceCard from '../components/SourceCard.svelte';
  import { get, type Operation, type Source } from '../lib/api';
  import { app } from '../lib/app.svelte';
  import { live } from '../lib/events.svelte';
  import { Loader } from '../lib/load.svelte';
  import { STATUS } from '../lib/status';

  const sources = new Loader(() => get<{ items: Source[] }>('/sources').then((r) => r.items));
  const active = new Loader(() =>
    Promise.all(
      ['running', 'queued', 'retry_wait', 'cancel_requested'].map((s) =>
        get<{ items: Operation[] }>(`/operations?state=${s}&kind=backup&limit=200`),
      ),
    ).then((pages) => pages.flatMap((p) => p.items)),
  );

  $effect(() => {
    void live.changes;
    void sources.reload();
    void active.reload();
  });

  const health = $derived(app.health.data);
  const counts = $derived.by(() => {
    const c: Record<string, number> = {};
    for (const s of health?.sources ?? []) c[s.status] = (c[s.status] ?? 0) + 1;
    return c;
  });
</script>

<svelte:head><title>Sources · Backups</title></svelte:head>

<div class="page-head">
  <h1>Sources</h1>
  {#if !app.readOnly}
    <a class="button primary" href="/sources/new">Protect a folder</a>
  {/if}
</div>

{#if health && health.sources.length}
  <p class="row summary" aria-label="Summary">
    {#each Object.entries(counts) as [status, n] (status)}
      <Badge
        tone={STATUS[status as keyof typeof STATUS].tone}
        label="{n} {STATUS[status as keyof typeof STATUS].label.toLowerCase()}"
      />
    {/each}
  </p>
{/if}
{#if health && health.reasons.length && health.status !== 'healthy'}
  {#each health.reasons.filter((r) => r.code === 'scheduler_stalled') as r (r.code)}
    <div class="notice bad" role="alert">{r.message}</div>
  {/each}
{/if}

<ErrorBox error={sources.error} title="Sources could not be loaded." />

{#if sources.data === undefined}
  <Loading />
{:else if sources.data.length === 0}
  <div class="card empty">
    <h2>Nothing is protected yet</h2>
    <p>
      Choose folders on this server and where to keep copies of them. You can keep several copies,
      for example one on a local disk and one offsite.
    </p>
    {#if !app.readOnly}<a class="button primary" href="/sources/new">Protect a folder</a>{/if}
  </div>
{:else}
  <div class="grid">
    {#each sources.data as source (source.id)}
      <SourceCard
        {source}
        health={health?.sources.find((h) => h.source_id === source.id)}
        active={(active.data ?? []).filter((o) => o.source_id === source.id)}
      />
    {/each}
  </div>
{/if}

<style>
  .summary {
    margin-bottom: 1rem;
  }
</style>
