<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import Badge from '../components/Badge.svelte';
  import Confirm from '../components/Confirm.svelte';
  import ErrorBox from '../components/ErrorBox.svelte';
  import Loading from '../components/Loading.svelte';
  import MaintenancePreview from '../components/MaintenancePreview.svelte';
  import RepositorySettings from '../components/RepositorySettings.svelte';
  import Time from '../components/Time.svelte';
  import {
    del,
    get,
    newKey,
    post,
    q,
    request,
    type Operation,
    type RepositoryHealth,
    type RepositoryView,
    type Schemas,
  } from '../lib/api';
  import { app } from '../lib/app.svelte';
  import { live } from '../lib/events.svelte';
  import { describeCron } from '../lib/format';
  import { Loader, toApiError } from '../lib/load.svelte';
  import { navigate } from '../lib/router.svelte';
  import { BACKEND_LABEL, KIND_LABEL, OP_STATE, REPO_STATUS, explainCategory } from '../lib/status';

  let { id }: { id: string } = $props();

  const repo = new Loader(() => request<RepositoryView>('GET', `/repositories/${id}`));
  const health = new Loader(() =>
    get<RepositoryHealth>(`/repositories/${id}/health`, { accept: [503] }),
  );
  const ops = new Loader(() =>
    get<{ items: Operation[] }>(`/operations${q({ repository_id: id, limit: 30 })}`).then((r) =>
      r.items.filter((o) => o.kind !== 'backup'),
    ),
  );

  $effect(() => {
    void live.changes;
    void health.reload();
    void ops.reload();
  });
  $effect(() => {
    void repo.reload();
  });

  const r = $derived(repo.data?.data);
  const etag = $derived(repo.data?.etag ?? null);
  const h = $derived(health.data);
  let message = $state('');
  let actionError = $state<ReturnType<typeof toApiError> | null>(null);
  let test = $state<Schemas['TestResult'] | null>(null);
  let testing = $state(false);
  let checkOpen = $state(false);
  let readData = $state(false);
  let removeOpen = $state(false);
  let showPreview = $state(false);

  async function act(fn: () => Promise<string | void>) {
    actionError = null;
    message = '';
    try {
      message = (await fn()) ?? '';
      live.bump();
    } catch (e) {
      actionError = toApiError(e);
    }
  }

  async function runTest() {
    testing = true;
    test = null;
    try {
      test = await post<Schemas['TestResult']>(`/repositories/${id}/test`);
      void repo.reload();
    } catch (e) {
      actionError = toApiError(e);
    } finally {
      testing = false;
    }
  }

  const init = () =>
    act(async () => {
      await post(`/repositories/${id}/init`, {}, { idempotencyKey: newKey() });
      test = null;
      return 'Repository setup queued. Follow it under Activity.';
    });

  const check = () =>
    act(async () => {
      await post(`/repositories/${id}/checks`, { read_data: readData });
      return 'Integrity check queued. Backups of this repository wait until it finishes.';
    });

  const remove = () =>
    act(async () => {
      await del(`/repositories/${id}`, { ifMatch: etag });
      app.refresh();
      navigate('/repositories');
    });

  const describeSecret = (s: { file?: string | null; env?: string | null }) =>
    s.file
      ? s.file.includes('/secrets/')
        ? 'stored by the server'
        : `file ${s.file}`
      : s.env
        ? `environment variable ${s.env}`
        : 'not set';
</script>

<svelte:head><title>{r?.name ?? 'Repository'} · Backups</title></svelte:head>

<ErrorBox error={repo.error} title="This repository could not be loaded." />

{#if !r}
  {#if !repo.error}<Loading />{/if}
{:else}
  <div class="page-head">
    <div>
      <p class="small muted"><a href="/repositories">Repositories</a> /</p>
      <h1>{r.name}</h1>
    </div>
    <div class="row">
      {#if h}<Badge tone={REPO_STATUS[h.status].tone} label={REPO_STATUS[h.status].label} />{/if}
      <button onclick={runTest} disabled={testing}
        ><Icon name="plug" />{testing ? 'Testing…' : 'Test connection'}</button
      >
      <button onclick={() => (checkOpen = true)}><Icon name="shield-check" />Check integrity</button
      >
      <a class="button" href="/browse?repository={id}"
        ><Icon name="folder-open" />Browse snapshots</a
      >
    </div>
  </div>

  {#if message}<div class="notice info" role="status">{message}</div>{/if}
  <ErrorBox error={actionError} />

  {#if test}
    {#if test.ok}
      <div class="notice ok" role="status">
        Connected in {test.duration_ms} ms. Repository id <code>{test.repository_identity}</code>.
        {#if test.conflicts_with.length}
          <strong>Another configured repository has the same identity:</strong>
          {test.conflicts_with.map(app.repoName).join(', ')}.
        {/if}
      </div>
    {:else}
      <div class="notice bad" role="alert">
        <strong>Connection test failed.</strong>
        {explainCategory(test.error?.category)}
        {#if test.error?.message}<div class="small">{test.error.message}</div>{/if}
        {#if test.error?.category === 'not_initialized' && !app.readOnly}
          <div class="form-actions">
            <button class="primary" onclick={init}><Icon name="database" />Set up repository</button
            >
          </div>
        {/if}
      </div>
    {/if}
  {/if}

  {#if h && h.reasons.length && h.status !== 'healthy'}
    <div class="notice {h.status === 'degraded' ? 'warn' : 'info'}">
      {h.reasons.map((x) => x.message).join('; ')}.
    </div>
  {/if}

  {#if r.identity?.conflicts_with.length}
    <div class="notice bad">
      This repository and {r.identity.conflicts_with.map(app.repoName).join(', ')} are the same storage
      (or a clone). Backups to it are refused until one of them is removed.
    </div>
  {/if}

  <div class="grid">
    <section class="card" aria-labelledby="storage">
      <h2 id="storage">Storage</h2>
      <dl class="facts">
        <dt>Type</dt>
        <dd>{BACKEND_LABEL[r.backend].long}</dd>
        <dt>Location</dt>
        <dd class="mono">{r.location}</dd>
        {#if r.s3}
          <dt>Endpoint</dt>
          <dd class="mono">{r.s3.endpoint}</dd>
          <dt>Region</dt>
          <dd>{r.s3.region}</dd>
          <dt>Access key ID</dt>
          <dd class="mono">{r.s3.access_key_id}</dd>
          <dt>Secret key</dt>
          <dd>
            {describeSecret(r.s3.secret_access_key)}
            {#if r.credentials.s3_secret_access_key && r.credentials.s3_secret_access_key !== 'ok'}
              <Badge tone="bad" label={r.credentials.s3_secret_access_key} />
            {/if}
          </dd>
        {/if}
        {#if r.backend === 'rest'}
          <dt>Server sign-in</dt>
          <dd>
            {#if r.rest}
              <span class="mono">{r.rest.username}</span>, password {describeSecret(
                r.rest.password,
              )}
              {#if r.credentials.rest_password}
                <Badge
                  tone={r.credentials.rest_password === 'ok' ? 'ok' : 'bad'}
                  label={r.credentials.rest_password === 'ok'
                    ? 'available'
                    : r.credentials.rest_password}
                />
              {/if}
            {:else}
              None
            {/if}
          </dd>
        {/if}
        <dt>Password</dt>
        <dd>
          {describeSecret(r.password)}
          <Badge
            tone={r.credentials.password === 'ok' ? 'ok' : 'bad'}
            label={r.credentials.password === 'ok' ? 'available' : r.credentials.password}
          />
        </dd>
        <dt>Repository id</dt>
        <dd class="mono">
          {#if r.identity}{r.identity.repository_identity.slice(0, 16)}… (verified <Time
              at={r.identity.verified_at}
            />){:else}<span class="muted">not verified yet; test the connection</span>{/if}
        </dd>
        <dt>Used by</dt>
        <dd>
          {#each r.used_by as s, i (s)}{i ? ', ' : ''}<a href="/sources/{s}">{app.sourceName(s)}</a
            >{:else}No sources{/each}
        </dd>
      </dl>
    </section>

    <section class="card" aria-labelledby="maint">
      <h2 id="maint">Maintenance</h2>
      <dl class="facts">
        <dt>Cleanup</dt>
        <dd>
          {r.shared ? 'Disabled (shared with other programs)' : describeCron(r.maintenance_cron)}
          {#if h?.next_maintenance_at}<div class="small muted">
              next <Time at={h.next_maintenance_at} />
            </div>{/if}
        </dd>
        <dt>Last cleanup</dt>
        <dd>
          {#if h?.last_maintenance}
            <Badge
              tone={OP_STATE[h.last_maintenance.state].tone}
              label={OP_STATE[h.last_maintenance.state].label}
            />
            <Time at={h.last_maintenance.finished_at} />
          {:else}<span class="muted">never</span>{/if}
        </dd>
        <dt>Integrity check</dt>
        <dd>
          {describeCron(r.check_cron)}{r.check_read_data ? ', reading all data' : ''}
          {#if h?.next_check_at}<div class="small muted">
              next <Time at={h.next_check_at} />
            </div>{/if}
        </dd>
        <dt>Last check</dt>
        <dd>
          {#if h?.last_check_at}
            <Badge
              tone={h.last_check_ok ? 'ok' : 'bad'}
              label={h.last_check_ok ? 'Passed' : 'Failed'}
            />
            <Time at={h.last_check_at} />
            <span class="small muted">({h.last_check_type})</span>
          {:else}<span class="muted">never</span>{/if}
        </dd>
        <dt>Deletion delay</dt>
        <dd>{r.keep_delete}</dd>
      </dl>
      {#if h?.maintenance_blocked}
        <p class="notice warn small">
          Cleanup is blocked until an integrity check succeeds. Run a check to unblock it.
        </p>
      {/if}
      <div class="form-actions">
        <button onclick={() => (showPreview = !showPreview)} aria-expanded={showPreview}
          ><Icon name="eye" />{showPreview ? 'Hide cleanup preview' : 'Preview cleanup…'}</button
        >
      </div>
    </section>
  </div>

  {#if showPreview}
    <MaintenancePreview repositoryId={id} shared={r.shared ?? false} />
  {/if}

  <section aria-labelledby="history">
    <h2 id="history">Setup, checks, cleanup and restores</h2>
    {#if ops.data?.length}
      <div class="card flush">
        <table class="responsive">
          <thead><tr><th>Operation</th><th>Result</th><th>When</th></tr></thead>
          <tbody>
            {#each ops.data as op (op.id)}
              <tr>
                <td data-label="Operation">{KIND_LABEL[op.kind]}</td>
                <td data-label="Result">
                  <Badge tone={OP_STATE[op.state].tone} label={OP_STATE[op.state].label} />
                  {#if op.error}<div class="small">{explainCategory(op.error.category)}</div>{/if}
                </td>
                <td data-label="When"
                  ><Time at={op.finished_at ?? op.started_at ?? op.created_at} /></td
                >
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else if ops.data}
      <div class="card empty">
        <Icon name="activity" />
        <p>Nothing has run on this repository yet besides backups.</p>
      </div>
    {:else}
      <Loading />
    {/if}
  </section>

  <section aria-labelledby="rsettings">
    <h2 id="rsettings">Settings</h2>
    <div class="card">
      <RepositorySettings repository={r} ifMatch={etag} onsaved={() => repo.reload()} />
    </div>
  </section>

  {#if !app.readOnly}
    <section aria-labelledby="rremove">
      <h2 id="rremove">Remove</h2>
      <div class="card">
        <p>
          Removing the repository from the configuration never deletes its data. Remove it from all
          sources first.
        </p>
        <button class="danger" disabled={r.used_by.length > 0} onclick={() => (removeOpen = true)}
          ><Icon name="trash" />Remove repository…</button
        >
      </div>
    </section>
  {/if}

  <Confirm
    bind:open={checkOpen}
    title="Check {r.name}?"
    confirmLabel="Start check"
    onconfirm={check}
  >
    <p>
      Backups and restores of this repository wait while the check runs. Other repositories are not
      affected.
    </p>
    <label class="check"
      ><input type="checkbox" bind:checked={readData} /> Also read and verify all stored data (slow, downloads
      everything)</label
    >
  </Confirm>
  <Confirm
    bind:open={removeOpen}
    title="Remove {r.name}?"
    confirmLabel="Remove repository"
    danger
    onconfirm={remove}
  >
    <p>The configuration entry is removed. The stored backups are not touched.</p>
  </Confirm>
{/if}
