<script lang="ts">
  import Badge from '../components/Badge.svelte';
  import Confirm from '../components/Confirm.svelte';
  import DestinationEditor from '../components/DestinationEditor.svelte';
  import ErrorBox from '../components/ErrorBox.svelte';
  import Loading from '../components/Loading.svelte';
  import RunList from '../components/RunList.svelte';
  import SourceForm from '../components/SourceForm.svelte';
  import Time from '../components/Time.svelte';
  import {
    del,
    get,
    request,
    type Destination,
    type Run,
    type Source,
    type SourceHealth,
  } from '../lib/api';
  import { backUpNow } from '../lib/actions';
  import { app } from '../lib/app.svelte';
  import { live } from '../lib/events.svelte';
  import { describeRetention, duration } from '../lib/format';
  import { Loader, toApiError } from '../lib/load.svelte';
  import { navigate } from '../lib/router.svelte';
  import { OP_STATE, STATUS, explainCategory } from '../lib/status';

  let { id }: { id: string } = $props();

  const source = new Loader(() => request<Source>('GET', `/sources/${id}`));
  const health = new Loader(() => get<SourceHealth>(`/sources/${id}/health`, { accept: [503] }));
  const runs = new Loader(() =>
    get<{ items: Run[] }>(`/sources/${id}/runs?limit=15`).then((r) => r.items),
  );

  $effect(() => {
    void live.changes;
    void health.reload();
    void runs.reload();
  });
  $effect(() => {
    void source.reload();
  });

  let message = $state('');
  let actionError = $state<ReturnType<typeof toApiError> | null>(null);
  let editing = $state<Destination | 'new' | null>(null);
  let confirmDelete = $state(false);
  let confirmRemoveDest = $state<Destination | null>(null);
  let removeDestOpen = $state(false);

  const src = $derived(source.data?.data);
  const etag = $derived(source.data?.etag ?? null);
  const h = $derived(health.data);
  const status = $derived(h?.status ?? 'unknown');
  const unusedRepos = $derived(
    (app.repositories.data ?? []).filter(
      (r) => !src?.destinations?.some((d) => d.repository_id === r.id),
    ),
  );

  async function act(fn: () => Promise<string | void>) {
    actionError = null;
    message = '';
    try {
      message = (await fn()) ?? '';
      live.bump();
    } catch (e) {
      actionError = toApiError(e);
      // Someone else changed the configuration: show the current state.
      if (actionError.status === 412) void source.reload();
    }
  }

  const changed = () => {
    void source.reload();
    void health.reload();
    app.refresh();
  };

  async function removeSource() {
    await act(async () => {
      await del(`/sources/${id}`, { ifMatch: etag });
      app.refresh();
      navigate('/');
    });
  }

  async function removeDestination(d: Destination) {
    await act(async () => {
      await del(`/sources/${id}/destinations/${d.repository_id}`, { ifMatch: etag });
      changed();
      return 'Destination removed. Its existing snapshots were kept.';
    });
  }
</script>

<svelte:head><title>{src?.name ?? 'Source'} · Backups</title></svelte:head>

<ErrorBox error={source.error} title="This source could not be loaded." />

{#if !src}
  {#if !source.error}<Loading />{/if}
{:else}
  <div class="page-head">
    <div>
      <p class="small muted"><a href="/">Sources</a> /</p>
      <h1>{src.name}</h1>
    </div>
    <div class="row">
      <Badge tone={STATUS[status].tone} label={STATUS[status].label} />
      <button
        class="primary"
        disabled={src.enabled === false || !src.destinations?.length}
        onclick={() => act(() => backUpNow(id))}>Back up now</button
      >
      <a class="button" href="/browse?source={id}">Browse backups</a>
    </div>
  </div>

  {#if message}<div class="notice info" role="status">{message}</div>{/if}
  <ErrorBox error={actionError} />

  {#if h && h.reasons.length && status !== 'healthy'}
    <div
      class="notice {status === 'degraded' ? 'warn' : status === 'unprotected' ? 'bad' : 'info'}"
    >
      <strong>{STATUS[status].label}:</strong>
      {h.reasons.map((r) => r.message).join('; ')}.
    </div>
  {/if}

  <p class="mono small muted">{src.paths.join(', ')}</p>

  <section aria-labelledby="copies">
    <div class="row spread">
      <h2 id="copies">Copies</h2>
      {#if !app.readOnly && unusedRepos.length}
        <button onclick={() => (editing = 'new')}>Add destination</button>
      {:else if !app.readOnly}
        <a class="button" href="/repositories/new?for={id}">Add a repository</a>
      {/if}
    </div>
    {#if !src.destinations?.length}
      <div class="card empty">
        <p>This source has no destinations, so nothing is being backed up.</p>
      </div>
    {:else}
      <div class="card flush">
        <table class="responsive">
          <thead>
            <tr>
              <th>Repository</th>
              <th>Status</th>
              <th>Last copy</th>
              <th>Last attempt</th>
              <th>Keeps</th>
              <th><span class="visually-hidden">Actions</span></th>
            </tr>
          </thead>
          <tbody>
            {#each src.destinations as d (d.repository_id)}
              {@const dh = h?.destinations.find((x) => x.repository_id === d.repository_id)}
              <tr>
                <td data-label="Repository">
                  <a href="/repositories/{d.repository_id}">{app.repoName(d.repository_id)}</a>
                </td>
                <td data-label="Status">
                  {#if dh}
                    {#if dh.active}
                      <Badge tone={OP_STATE[dh.active].tone} label={OP_STATE[dh.active].label} />
                    {:else}
                      <Badge tone={STATUS[dh.status].tone} label={STATUS[dh.status].label} />
                    {/if}
                  {/if}
                </td>
                <td data-label="Last copy">
                  <Time at={dh?.last_success_at} />
                  {#if dh?.max_backup_age_seconds}
                    <div class="small muted">
                      expected every {duration(dh.max_backup_age_seconds)}
                    </div>
                  {/if}
                </td>
                <td data-label="Last attempt">
                  {#if dh?.last_attempt_state}
                    <Badge
                      tone={OP_STATE[dh.last_attempt_state].tone}
                      label={OP_STATE[dh.last_attempt_state].label}
                    />
                    <Time at={dh.last_attempt_at} />
                    {#if dh.last_error_category && dh.last_attempt_state !== 'succeeded'}
                      <div class="small">{explainCategory(dh.last_error_category)}</div>
                    {/if}
                  {:else}
                    <span class="muted">none</span>
                  {/if}
                </td>
                <td data-label="Keeps" class="small">
                  {describeRetention(d.retention)}{#if d.enabled === false}
                    <div><Badge tone="muted" label="Disabled" /></div>{/if}
                </td>
                <td data-label="">
                  <div class="row">
                    <button
                      disabled={src.enabled === false || d.enabled === false}
                      onclick={() => act(() => backUpNow(id, [d.repository_id]))}
                      aria-label="Back up to {app.repoName(d.repository_id)} only">Back up</button
                    >
                    {#if !app.readOnly}
                      <button
                        onclick={() => (editing = d)}
                        aria-label="Edit destination {app.repoName(d.repository_id)}">Edit</button
                      >
                      <button
                        class="danger"
                        onclick={() => {
                          confirmRemoveDest = d;
                          removeDestOpen = true;
                        }}
                        aria-label="Remove destination {app.repoName(d.repository_id)}"
                        >Remove</button
                      >
                    {/if}
                  </div>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </section>

  {#if editing}
    <DestinationEditor
      sourceId={id}
      destination={editing === 'new' ? null : editing}
      repositories={editing === 'new' ? unusedRepos : (app.repositories.data ?? [])}
      ifMatch={etag}
      onclose={(saved) => {
        editing = null;
        if (saved) changed();
      }}
    />
  {/if}

  <section aria-labelledby="runs">
    <h2 id="runs">Recent runs</h2>
    <ErrorBox error={runs.error} />
    {#if runs.data}
      <RunList runs={runs.data} sourceId={id} />
    {:else}
      <Loading />
    {/if}
  </section>

  <section aria-labelledby="settings">
    <h2 id="settings">Settings</h2>
    <div class="card">
      {#key etag}
        <SourceForm source={src} ifMatch={etag} onsaved={changed} />
      {/key}
    </div>
  </section>

  {#if !app.readOnly}
    <section aria-labelledby="danger">
      <h2 id="danger">Remove</h2>
      <div class="card">
        <p>
          Removing this source stops its backups. Snapshots already stored in the repositories are
          kept and stay browsable from the repository pages.
        </p>
        <button class="danger" onclick={() => (confirmDelete = true)}>Remove source…</button>
      </div>
    </section>
  {/if}

  <Confirm
    bind:open={confirmDelete}
    title="Remove {src.name}?"
    confirmLabel="Remove source"
    danger
    onconfirm={removeSource}
  >
    <p>Backups stop. No backup data is deleted.</p>
  </Confirm>
  <Confirm
    bind:open={removeDestOpen}
    title="Stop copying to {confirmRemoveDest
      ? app.repoName(confirmRemoveDest.repository_id)
      : ''}?"
    confirmLabel="Remove destination"
    danger
    onconfirm={() => removeDestination(confirmRemoveDest!)}
  >
    <p>Existing snapshots in that repository are kept but no longer cleaned up automatically.</p>
  </Confirm>
{/if}
