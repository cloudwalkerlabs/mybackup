<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { tick } from 'svelte';
  import Badge from '../components/Badge.svelte';
  import ErrorBox from '../components/ErrorBox.svelte';
  import Loading from '../components/Loading.svelte';
  import { get, newKey, post, type Operation, type Schemas } from '../lib/api';
  import { cancelOperation } from '../lib/actions';
  import { app } from '../lib/app.svelte';
  import { live } from '../lib/events.svelte';
  import { bytes, count, shortId } from '../lib/format';
  import { toApiError } from '../lib/load.svelte';
  import { crumbs } from '../lib/paths';
  import { OP_STATE, explainCategory, isActive } from '../lib/status';

  let { query }: { query: URLSearchParams } = $props();

  // The request is fixed for the lifetime of this page.
  // svelte-ignore state_referenced_locally
  const repo = query.get('repository') ?? '';
  // svelte-ignore state_referenced_locally
  const snapshot = query.get('snapshot') ?? '';
  // svelte-ignore state_referenced_locally
  const tokens = query.getAll('token');
  // svelte-ignore state_referenced_locally
  const sourceId = query.get('source');
  const names = tokens.map((t) =>
    crumbs(t)
      .slice(1)
      .map((c) => c.name)
      .join('/'),
  );

  const stamp = new Date().toISOString().replace(/[-:]/g, '').replace(/\..*/, '');
  let target = $state(`restore-${stamp}-${shortId(snapshot)}`);
  let conflict = $state<Schemas['ConflictMode']>('fail');
  let step = $state<'options' | 'preview' | 'running'>('options');
  let preview = $state<Schemas['RestorePreview'] | null>(null);
  let op = $state<Operation | null>(null);
  let error = $state<ReturnType<typeof toApiError> | null>(null);
  let busy = $state(false);
  let heading: HTMLHeadingElement | undefined = $state();
  const key = newKey();

  const body = () => ({ tokens, target: target.trim(), conflict });
  const base = `/repositories/${repo}/snapshots/${snapshot}/restore`;
  const restoreRoot = $derived(app.info.data?.restore_root);

  async function show(s: typeof step) {
    step = s;
    await tick();
    heading?.focus();
  }

  async function doPreview(e?: SubmitEvent) {
    e?.preventDefault();
    busy = true;
    error = null;
    try {
      preview = await post(`${base}/preview`, body());
      await show('preview');
    } catch (x) {
      error = toApiError(x);
    } finally {
      busy = false;
    }
  }

  async function start() {
    busy = true;
    error = null;
    try {
      op = await post<Operation>(base, body(), { idempotencyKey: key });
      await show('running');
    } catch (x) {
      error = toApiError(x);
    } finally {
      busy = false;
    }
  }

  $effect(() => {
    void live.changes;
    if (op && isActive(op.state)) {
      void get<Operation>(`/operations/${op.id}`).then((o) => (op = o));
    }
  });

  const progress = $derived(op ? (live.progress[op.id] ?? op.progress) : null);
</script>

<svelte:head><title>Restore · Backups</title></svelte:head>

<div class="page-head">
  <div>
    <p class="small muted">
      <a
        href="/browse?{new URLSearchParams({
          repository: repo,
          snapshot,
          ...(sourceId ? { source: sourceId } : {}),
        })}">Browse backups</a
      > /
    </p>
    <h1>Restore</h1>
  </div>
</div>

<ol class="steps" aria-label="Steps">
  <li aria-current={step === 'options' ? 'step' : undefined}>Destination</li>
  <li aria-current={step === 'preview' ? 'step' : undefined}>Review</li>
  <li aria-current={step === 'running' ? 'step' : undefined}>Restore</li>
</ol>

<div class="card wizard">
  <dl class="facts">
    <dt>From</dt>
    <dd>{app.repoName(repo)}, snapshot <span class="mono">{shortId(snapshot)}</span></dd>
    <dt>What</dt>
    <dd class="mono">
      {#if tokens.length}{names.map((n) => `/${n}`).join(', ')}{:else}The whole snapshot{/if}
    </dd>
  </dl>

  <ErrorBox {error} title="The restore could not be started." />

  {#if !restoreRoot && app.info.data}
    <div class="notice warn">
      Restores are disabled on this server: no restore directory is configured. Set
      <code>--restore-root</code> (or <code>[server] restore_root</code>) and restart. Single files
      can still be downloaded from the browser.
    </div>
  {:else if step === 'options'}
    <form onsubmit={doPreview}>
      <h2 tabindex="-1" bind:this={heading}>Where to restore</h2>
      <p>
        Files are restored into a folder below <code>{restoreRoot}</code>, keeping their full paths.
        Original locations are never overwritten from here.
      </p>
      <div class="field">
        <label for="rs-target">Folder name</label>
        <input id="rs-target" bind:value={target} aria-invalid={!!error?.field('target')} />
        {#if error?.field('target')}<span class="error">{error.field('target')}</span>{/if}
        <span class="hint mono">{restoreRoot}/{target}</span>
      </div>
      <fieldset>
        <legend>If files already exist there</legend>
        <label class="check"
          ><input type="radio" bind:group={conflict} value="fail" /> Stop without changing anything</label
        >
        <label class="check"
          ><input type="radio" bind:group={conflict} value="overwrite" /> Overwrite them (other files
          are left alone)</label
        >
      </fieldset>
      <div class="form-actions">
        <button type="submit" class="primary" disabled={busy}
          >Review<Icon name="arrow-right" /></button
        >
      </div>
    </form>
  {:else if step === 'preview' && preview}
    <h2 tabindex="-1" bind:this={heading}>Review</h2>
    <dl class="facts">
      <dt>Restores</dt>
      <dd>
        {[
          count(preview.files, 'file'),
          preview.dirs ? count(preview.dirs, 'folder') : '',
          preview.symlinks ? count(preview.symlinks, 'symlink') : '',
        ]
          .filter(Boolean)
          .join(', ')} ({bytes(preview.bytes)})
      </dd>
      <dt>Into</dt>
      <dd class="mono">{preview.target}</dd>
      <dt>Free space</dt>
      <dd>
        {bytes(preview.free_bytes)}
        {#if preview.free_bytes != null && preview.free_bytes < preview.bytes}
          <Badge tone="bad" label="not enough" />
        {/if}
      </dd>
      {#if preview.existing}
        <dt>Already there</dt>
        <dd>
          {count(preview.existing, 'file')}
          {conflict === 'overwrite' ? 'will be overwritten' : ''}
        </dd>
      {/if}
      {#if preview.special_skipped}
        <dt>Skipped</dt>
        <dd>{count(preview.special_skipped, 'special file')} (devices, sockets, …)</dd>
      {/if}
    </dl>
    {#if preview.problems.length}
      <div class="notice bad" role="alert">
        <strong>This restore cannot run:</strong>
        <ul>
          {#each preview.problems as p (p)}<li>{p}</li>{/each}
        </ul>
      </div>
    {:else if preview.target_nonempty}
      <p class="notice warn">The folder already exists and is not empty.</p>
    {/if}
    <div class="form-actions">
      <button class="primary" disabled={busy || !preview.can_restore} onclick={start}
        ><Icon name="history" />Restore {count(preview.files, 'file')}</button
      >
      <button onclick={() => show('options')}><Icon name="arrow-left" />Back</button>
    </div>
  {:else if step === 'running' && op}
    <h2 tabindex="-1" bind:this={heading}>
      Restore <Badge tone={OP_STATE[op.state].tone} label={OP_STATE[op.state].label} />
    </h2>
    {#if op.state === 'queued'}
      <p>Waiting to start (restores run one at a time by default).</p>
    {/if}
    {#if op.state === 'running'}
      <progress
        max={progress?.total || undefined}
        value={progress?.total ? progress.done : undefined}
        aria-label="Restore progress"
      ></progress>
      {#if progress?.total}<p class="small muted">
          {bytes(progress.done)} of {bytes(progress.total)}
        </p>{/if}
    {/if}
    {#if op.state === 'succeeded' && op.result?.restore}
      <div class="notice ok" role="status">
        Restored {count(op.result.restore.files_restored, 'file')} ({bytes(
          op.result.restore.bytes_restored,
        )}) to <code>{op.params.restore?.target}</code>.
        {#if op.result.restore.files_unchanged}
          {count(op.result.restore.files_unchanged, 'file')} were already up to date.
        {/if}
      </div>
    {:else if op.error}
      <div class="notice bad" role="alert">
        {explainCategory(op.error.category)}
        {#if op.state === 'interrupted' || op.state === 'failed' || op.state === 'cancelled'}
          Files restored before it stopped are left in <code>{op.params.restore?.target}</code>;
          nothing is rolled back.
        {/if}
        <div class="small">{op.error.message}</div>
      </div>
    {/if}
    <div class="form-actions">
      {#if isActive(op.state) && op.state !== 'cancel_requested'}
        <button onclick={() => cancelOperation(op!.id).then(() => live.bump())}
          ><Icon name="x" />Cancel restore</button
        >
      {/if}
      <a class="button" href="/activity"><Icon name="activity" />View in Activity</a>
    </div>
  {:else}
    <Loading />
  {/if}
</div>

<style>
  .wizard {
    max-width: 46rem;
  }

  .wizard h2:focus {
    outline: none;
  }

  .wizard dl {
    margin-bottom: 1rem;
  }
</style>
