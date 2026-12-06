<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import Badge from '../components/Badge.svelte';
  import ErrorBox from '../components/ErrorBox.svelte';
  import Loading from '../components/Loading.svelte';
  import {
    fileUrl,
    get,
    q,
    type SnapshotView,
    type Source,
    type TreeEntry,
    type TreeListing,
  } from '../lib/api';
  import { app } from '../lib/app.svelte';
  import { bytes, count, dateTime, shortId } from '../lib/format';
  import { Loader, toApiError } from '../lib/load.svelte';
  import { crumbs } from '../lib/paths';
  import { navigate } from '../lib/router.svelte';

  let { query }: { query: URLSearchParams } = $props();

  const sourceId = $derived(query.get('source'));
  const dir = $derived(query.get('dir'));

  const source = new Loader(async () =>
    sourceId ? await get<Source>(`/sources/${sourceId}`) : null,
  );
  $effect(() => {
    void sourceId;
    void source.reload();
  });

  // Repositories to choose from: the source's destinations, or all of them.
  const repoChoices = $derived(
    sourceId
      ? (source.data?.destinations ?? []).map((d) => d.repository_id)
      : (app.repositories.data ?? []).map((r) => r.id),
  );
  const repoId = $derived(query.get('repository') ?? repoChoices[0] ?? null);

  const snapshots = new Loader(async () => {
    if (!repoId) return [];
    const p = await get<{ items: SnapshotView[] }>(
      `/repositories/${repoId}/snapshots${q({ source_id: sourceId, limit: 200 })}`,
    );
    return p.items;
  });
  $effect(() => {
    void repoId;
    void snapshots.reload();
  });

  const snapshotId = $derived(query.get('snapshot') ?? snapshots.data?.[0]?.id ?? null);
  const snapshot = $derived(snapshots.data?.find((s) => s.id === snapshotId));

  let entries = $state<TreeEntry[]>([]);
  let next = $state<string | null>(null);
  let treeError = $state<ReturnType<typeof toApiError> | null>(null);
  let treeLoading = $state(false);
  let selected = $state<Record<string, string>>({});
  let directory = $state<TreeListing['directory'] | null>(null);

  async function loadTree(more = false) {
    if (!repoId || !snapshotId) return;
    treeLoading = true;
    treeError = null;
    try {
      const l = await get<TreeListing>(
        `/repositories/${repoId}/snapshots/${snapshotId}/tree${q({
          token: dir,
          limit: 200,
          cursor: more ? next : null,
        })}`,
      );
      entries = more ? [...entries, ...l.entries] : l.entries;
      next = l.next_cursor ?? null;
      directory = l.directory;
    } catch (e) {
      treeError = toApiError(e);
      if (!more) entries = [];
    } finally {
      treeLoading = false;
    }
  }

  $effect(() => {
    void repoId;
    void snapshotId;
    void dir;
    void loadTree();
  });

  // A different snapshot means a different selection.
  let lastSnapshot: string | null = null;
  $effect(() => {
    if (snapshotId !== lastSnapshot) {
      lastSnapshot = snapshotId;
      selected = {};
    }
  });

  function go(params: Record<string, string | null>, replace = false) {
    const p = new URLSearchParams(query);
    for (const [k, v] of Object.entries(params)) {
      if (v === null) p.delete(k);
      else p.set(k, v);
    }
    navigate(`/browse?${p}`, replace);
  }

  function toggle(e: TreeEntry) {
    if (selected[e.token]) delete selected[e.token];
    else selected[e.token] = e.path;
  }

  function restoreHref(tokens: string[]) {
    const p = new URLSearchParams({ repository: repoId!, snapshot: snapshotId! });
    for (const t of tokens) p.append('token', t);
    if (sourceId) p.set('source', sourceId);
    return `/restore?${p}`;
  }

  const selectedTokens = $derived(Object.keys(selected));
  const path = $derived(crumbs(dir));
</script>

<svelte:head><title>Browse backups · Backups</title></svelte:head>

<div class="page-head">
  <div>
    <p class="small muted">
      {#if sourceId}<a href="/">Sources</a> /
        <a href="/sources/{sourceId}">{source.data?.name ?? '…'}</a>
        /{:else}<a href="/repositories">Repositories</a> /{/if}
    </p>
    <h1>Browse backups</h1>
  </div>
</div>

<ErrorBox error={source.error} />

<div class="card pickers">
  <div class="row">
    <div class="field">
      <label for="br-repo">Repository</label>
      <select
        id="br-repo"
        value={repoId ?? ''}
        onchange={(e) => go({ repository: e.currentTarget.value, snapshot: null, dir: null })}
      >
        {#each repoChoices as id (id)}<option value={id}>{app.repoName(id)}</option>{/each}
      </select>
    </div>
    <div class="field grow">
      <label for="br-snap">Snapshot</label>
      <select
        id="br-snap"
        value={snapshotId ?? ''}
        disabled={!snapshots.data?.length}
        onchange={(e) => go({ snapshot: e.currentTarget.value, dir: null })}
      >
        {#each snapshots.data ?? [] as s (s.id)}
          <option value={s.id}
            >{dateTime(s.time)} · {shortId(s.id)}{s.source_id ? '' : ' · external'}{s.incomplete
              ? ' · incomplete'
              : ''}{!sourceId && s.source_id ? ` · ${app.sourceName(s.source_id)}` : ''}</option
          >
        {/each}
      </select>
    </div>
  </div>
  {#if snapshot}
    <p class="small muted">
      {count(snapshot.summary?.files, 'file')} · {bytes(snapshot.summary?.bytes)} · from {snapshot.hostname}
      · <span class="mono">{snapshot.paths.join(', ')}</span>
      {#if !snapshot.managed}<Badge tone="muted" label="Not created by this service" />{/if}
    </p>
    {#if snapshot.incomplete}
      <p class="notice warn small">
        Some files could not be read when this snapshot was made; it may be missing files.
      </p>
    {/if}
  {/if}
</div>

<ErrorBox error={snapshots.error} title="Snapshots could not be listed." />

{#if !repoChoices.length}
  <div class="card empty"><p>No repositories to browse.</p></div>
{:else if snapshots.data === undefined}
  <Loading />
{:else if snapshots.data.length === 0}
  <div class="card empty"><p>No snapshots in {app.repoName(repoId ?? '')} yet.</p></div>
{:else}
  <div class="row spread toolbar">
    <nav aria-label="Folder">
      <ol class="crumbs">
        {#each path as c, i (c.token)}
          <li>
            {#if i === path.length - 1}
              <span aria-current="location">{c.name}</span>
            {:else}
              <a
                href="/browse?{new URLSearchParams({ ...Object.fromEntries(query), dir: c.token })}"
                >{c.name}</a
              >
            {/if}
          </li>
        {/each}
      </ol>
    </nav>
    <div class="row">
      {#if selectedTokens.length}
        <a class="button primary" href={restoreHref(selectedTokens)}
          ><Icon name="history" />Restore {count(selectedTokens.length, 'selected item')}</a
        >
        <button onclick={() => (selected = {})}>Clear selection</button>
      {:else}
        <a class="button" href={restoreHref(directory && path.length > 1 ? [directory.token] : [])}
          ><Icon name="history" />{path.length > 1
            ? 'Restore this folder'
            : 'Restore whole snapshot'}</a
        >
      {/if}
    </div>
  </div>

  <ErrorBox error={treeError} title="This folder could not be read." />

  <div class="card flush">
    <table class="responsive tree">
      <thead>
        <tr>
          <th><span class="visually-hidden">Select</span></th>
          <th>Name</th>
          <th class="num">Size</th>
          <th>Modified</th>
          <th><span class="visually-hidden">Download</span></th>
        </tr>
      </thead>
      <tbody>
        {#if path.length > 1}
          <tr>
            <td data-label=""></td>
            <td data-label="">
              <a
                href="/browse?{new URLSearchParams({
                  ...Object.fromEntries(query),
                  dir: path[path.length - 2]!.token,
                })}"><Icon name="corner-left-up" class="entry" />Parent folder</a
              >
            </td>
            <td data-label=""></td>
            <td data-label=""></td>
            <td data-label=""></td>
          </tr>
        {/if}
        {#each entries as e (e.token)}
          <tr>
            <td data-label="">
              <input
                type="checkbox"
                checked={!!selected[e.token]}
                onchange={() => toggle(e)}
                aria-label="Select {e.name} for restore"
              />
            </td>
            <td data-label="Name" class="name">
              {#if e.type === 'dir'}
                <a
                  href="/browse?{new URLSearchParams({
                    ...Object.fromEntries(query),
                    dir: e.token,
                  })}"><Icon name="folder" class="entry dir" />{e.name}/</a
                >
              {:else if e.type === 'symlink'}
                <span><Icon name="corner-down-right" class="entry" />{e.name}</span>
                <span class="small muted">→ {e.link_target}</span>
              {:else}
                <span><Icon name="file" class="entry" />{e.name}</span>
                {#if e.type === 'other'}<span class="small muted">(special file)</span>{/if}
              {/if}
              {#if e.utf8 === false}
                <span
                  class="small muted"
                  title="The name is not valid UTF-8 and is shown approximately"
                  >(non-UTF-8 name)</span
                >
              {/if}
            </td>
            <td data-label="Size" class="num">{e.type === 'file' ? bytes(e.size) : ''}</td>
            <td data-label="Modified">{dateTime(e.mtime)}</td>
            <td data-label="">
              {#if e.type === 'file'}
                <a
                  class="button"
                  href={fileUrl(repoId!, snapshotId!, e.token)}
                  download
                  aria-label="Download {e.name}"><Icon name="download" />Download</a
                >
              {/if}
            </td>
          </tr>
        {:else}
          {#if !treeLoading && !treeError}
            <tr><td colspan="5" data-label="" class="muted">This folder is empty.</td></tr>
          {/if}
        {/each}
      </tbody>
    </table>
  </div>
  {#if treeLoading}<Loading />{/if}
  {#if next && !treeLoading}
    <button class="more" onclick={() => loadTree(true)}>Show more</button>
  {/if}
{/if}

<style>
  .pickers {
    margin-bottom: 1rem;
  }

  .pickers .field {
    margin-bottom: 0.5rem;
    min-width: 12rem;
  }

  .grow {
    flex: 1;
  }

  .toolbar {
    margin-bottom: 0.75rem;
  }

  .crumbs {
    display: flex;
    flex-wrap: wrap;
    list-style: none;
    padding: 0;
    margin: 0;
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  }

  .crumbs li + li::before {
    content: '/';
    margin: 0 0.35rem;
    color: var(--muted);
  }

  .crumbs li:nth-child(2)::before {
    content: '';
    margin: 0;
  }

  .tree .name {
    overflow-wrap: anywhere;
  }

  .tree :global(.entry) {
    margin-right: 0.4rem;
    color: var(--muted);
  }

  .tree :global(.entry.dir) {
    color: var(--accent);
  }

  .more {
    margin-top: 0.75rem;
  }
</style>
