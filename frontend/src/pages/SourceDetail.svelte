<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import Badge from '../components/Badge.svelte';
  import Confirm from '../components/Confirm.svelte';
  import DestinationBackupButton from '../components/DestinationBackupButton.svelte';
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
  import { app } from '../lib/app.svelte';
  import { live } from '../lib/events.svelte';
  import { describeCron, describeRetention } from '../lib/format';
  import { Loader, toApiError } from '../lib/load.svelte';
  import { navigate } from '../lib/router.svelte';
  import { backupStatus, explainCategory } from '../lib/status';

  let { id, query }: { id: string; query: URLSearchParams } = $props();

  const TABS = [
    { key: 'overview', label: 'Overview' },
    { key: 'history', label: 'History' },
    { key: 'settings', label: 'Settings' },
  ] as const;
  type Tab = (typeof TABS)[number]['key'];
  const tab = $derived<Tab>(TABS.find((t) => t.key === query.get('tab'))?.key ?? 'overview');
  const tabHref = (t: Tab) => (t === 'overview' ? `/sources/${id}` : `/sources/${id}?tab=${t}`);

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
      <p class="mono small muted paths">{src.paths.join(', ')}</p>
    </div>
    <a class="button" href="/browse?source={id}"><Icon name="folder-open" />Browse backups</a>
  </div>

  <nav class="tabs" aria-label="Source sections">
    {#each TABS as t (t.key)}
      <a href={tabHref(t.key)} aria-current={tab === t.key ? 'page' : undefined}>{t.label}</a>
    {/each}
  </nav>

  {#if message}<div class="notice info" role="status">{message}</div>{/if}
  <ErrorBox error={actionError} />

  {#if tab === 'overview'}
    <section aria-labelledby="source-repositories">
      <h2 id="source-repositories">Repositories</h2>
      {#if !src.destinations?.length}
        <div class="card empty">
          <Icon name="database" />
          <p>No copies are configured, so nothing is being backed up.</p>
          {#if !app.readOnly}
            <a class="button" href={tabHref('settings')}><Icon name="plus" />Add a copy</a>
          {/if}
        </div>
      {:else}
        <ul class="card flush copies" aria-label="Repositories">
          {#each src.destinations as d (d.repository_id)}
            {@const dh = h?.destinations.find((x) => x.repository_id === d.repository_id)}
            {@const retry =
              !dh?.active &&
              (dh?.last_attempt_state === 'failed' || dh?.last_attempt_state === 'interrupted')}
            {@const name = dh?.repository_name ?? app.repoName(d.repository_id)}
            <li>
              <div class="row spread">
                <a href="/repositories/{d.repository_id}">{name}</a>
                {#if dh}
                  {@const badge = backupStatus(dh)}
                  <Badge tone={badge.tone} label={badge.label} />
                {/if}
              </div>
              <div class="small muted">
                Last backed up <Time at={dh?.last_success_at} />
                {#if dh?.next_due_at}
                  · Next <Time at={dh.next_due_at} />
                {/if}
              </div>
              <div class="small muted">{describeCron(d.cron)}</div>
              {#if retry}
                <div class="small failure">
                  Last attempt failed <Time at={dh?.last_attempt_at} />.
                  {explainCategory(dh?.last_error_category)}
                </div>
              {/if}
              <DestinationBackupButton
                sourceId={id}
                sourceName={src.name}
                repositoryId={d.repository_id}
                repositoryName={name}
                disabled={src.enabled === false || d.enabled === false}
                {retry}
              />
            </li>
          {/each}
        </ul>
      {/if}
    </section>
  {:else if tab === 'history'}
    <section aria-label="Backup history">
      <ErrorBox error={runs.error} />
      {#if runs.data}
        <RunList runs={runs.data} sourceId={id} />
      {:else}
        <Loading />
      {/if}
    </section>
  {:else}
    <section aria-labelledby="general">
      <h2 id="general">Source settings</h2>
      <div class="card">
        <SourceForm source={src} ifMatch={etag} onsaved={changed} />
      </div>
    </section>

    <section aria-labelledby="dest">
      <div class="row spread">
        <h2 id="dest">Repositories</h2>
        {#if !app.readOnly && unusedRepos.length}
          <button onclick={() => (editing = 'new')}><Icon name="plus" />Add destination</button>
        {:else if !app.readOnly}
          <a class="button" href="/repositories/new?for={id}"
            ><Icon name="plus" />Add a repository</a
          >
        {/if}
      </div>
      {#if !src.destinations?.length}
        <div class="card empty">
          <Icon name="database" />
          <p>No copies yet.</p>
        </div>
      {:else}
        <div class="card flush">
          <table class="responsive">
            <thead>
              <tr>
                <th>Repository</th>
                <th>Schedule</th>
                <th>Keeps</th>
                <th><span class="visually-hidden">Actions</span></th>
              </tr>
            </thead>
            <tbody>
              {#each src.destinations as d (d.repository_id)}
                <tr>
                  <td data-label="Repository">
                    <a href="/repositories/{d.repository_id}">{app.repoName(d.repository_id)}</a>
                    {#if d.enabled === false}<Badge tone="muted" label="Disabled" />{/if}
                  </td>
                  <td data-label="Schedule" class="small">{describeCron(d.cron)}</td>
                  <td data-label="Keeps" class="small">{describeRetention(d.retention)}</td>
                  <td data-label="">
                    {#if !app.readOnly}
                      <div class="row">
                        <button
                          onclick={() => (editing = d)}
                          aria-label="Edit destination {app.repoName(d.repository_id)}"
                          ><Icon name="pencil" />Edit</button
                        >
                        <button
                          class="danger"
                          onclick={() => {
                            confirmRemoveDest = d;
                            removeDestOpen = true;
                          }}
                          aria-label="Remove destination {app.repoName(d.repository_id)}"
                          ><Icon name="trash" />Remove</button
                        >
                      </div>
                    {/if}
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

    {#if !app.readOnly}
      <section aria-labelledby="danger">
        <h2 id="danger">Remove</h2>
        <div class="card">
          <p>
            Removing this source stops its backups. Snapshots already stored in the repositories are
            kept and stay browsable from the repository pages.
          </p>
          <button class="danger" onclick={() => (confirmDelete = true)}
            ><Icon name="trash" />Remove source…</button
          >
        </div>
      </section>
    {/if}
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

<style>
  .paths {
    margin: 0.25rem 0 0;
  }

  .copies {
    list-style: none;
    margin: 0;
  }

  .copies li {
    padding: 0.75rem 1rem;
  }

  .copies li + li {
    border-top: 1px solid var(--border);
  }

  .failure {
    margin-top: 0.5rem;
    color: var(--bad);
  }
</style>
