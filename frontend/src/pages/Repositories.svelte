<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import Badge from '../components/Badge.svelte';
  import ErrorBox from '../components/ErrorBox.svelte';
  import Loading from '../components/Loading.svelte';
  import Time from '../components/Time.svelte';
  import { app } from '../lib/app.svelte';
  import { BACKEND_ICON } from '../lib/icons';
  import { BACKEND_LABEL, REPO_STATUS } from '../lib/status';

  $effect(() => {
    void app.repositories.reload();
  });

  const health = (id: string) => app.health.data?.repositories.find((r) => r.repository_id === id);
</script>

<svelte:head><title>Repositories · Backups</title></svelte:head>

<div class="page-head">
  <h1>Repositories</h1>
  {#if !app.readOnly}<a class="button primary" href="/repositories/new"
      ><Icon name="plus" />Add repository</a
    >{/if}
</div>
<p class="muted">Where copies are stored. A repository can hold copies of several sources.</p>

<ErrorBox error={app.repositories.error} title="Repositories could not be loaded." />

{#if app.repositories.data === undefined}
  <Loading />
{:else if app.repositories.data.length === 0}
  <div class="card empty">
    <Icon name="database" />
    <h2>No repositories yet</h2>
    <p>Add a local directory, S3-compatible bucket or Restic REST server to keep backups in.</p>
    {#if !app.readOnly}<a class="button primary" href="/repositories/new"
        ><Icon name="plus" />Add repository</a
      >{/if}
  </div>
{:else}
  <div class="card flush">
    <table class="responsive">
      <thead>
        <tr>
          <th>Name</th>
          <th>Status</th>
          <th>Storage</th>
          <th>Used by</th>
          <th>Last integrity check</th>
        </tr>
      </thead>
      <tbody>
        {#each app.repositories.data as r (r.id)}
          {@const h = health(r.id)}
          <tr>
            <td data-label="Name"><a href="/repositories/{r.id}">{r.name}</a></td>
            <td data-label="Status">
              {#if h}<Badge
                  tone={REPO_STATUS[h.status].tone}
                  label={REPO_STATUS[h.status].label}
                />{/if}
              {#if r.credentials.password !== 'ok'}
                <div><Badge tone="bad" label="Password {r.credentials.password}" /></div>
              {/if}
            </td>
            <td data-label="Storage">
              <span class="small"
                ><Icon name={BACKEND_ICON[r.backend]} /> {BACKEND_LABEL[r.backend].short}</span
              >
              <div class="mono small muted">{r.location}</div>
            </td>
            <td data-label="Used by">
              {r.used_by.length
                ? r.used_by.map((id) => app.sourceName(id)).join(', ')
                : 'No sources'}
            </td>
            <td data-label="Last check">
              <Time at={h?.last_check_at} />
              {#if h?.last_check_ok === false}<div><Badge tone="bad" label="Failed" /></div>{/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}
