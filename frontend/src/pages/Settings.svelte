<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import ErrorBox from '../components/ErrorBox.svelte';
  import Loading from '../components/Loading.svelte';
  import Time from '../components/Time.svelte';
  import { get, post, type Schemas } from '../lib/api';
  import { app } from '../lib/app.svelte';
  import { Loader, toApiError } from '../lib/load.svelte';

  const audit = new Loader(() =>
    get<{ items: Schemas['AuditEvent'][] }>('/audit-events?limit=30').then((r) => r.items),
  );
  $effect(() => {
    void audit.reload();
  });

  let reloadMsg = $state('');
  let reloadError = $state<ReturnType<typeof toApiError> | null>(null);

  async function reload() {
    reloadMsg = '';
    reloadError = null;
    try {
      const r = await post<Schemas['ReloadResult']>('/config/reload');
      reloadMsg = r.changed
        ? `Configuration reloaded.${r.restart_required ? ' Server and authentication changes take effect after a restart.' : ''}`
        : 'The configuration file has not changed.';
      app.refresh();
      void audit.reload();
    } catch (e) {
      reloadError = toApiError(e);
    }
  }

  const info = $derived(app.info.data);
  const sched = $derived(app.health.data?.scheduler);

  const ACTIONS: Record<string, string> = {
    'source.create': 'Source added',
    'source.update': 'Source changed',
    'source.delete': 'Source removed',
    'destination.create': 'Destination added',
    'destination.update': 'Destination changed',
    'destination.delete': 'Destination removed',
    'repository.create': 'Repository added',
    'repository.update': 'Repository changed',
    'repository.delete': 'Repository removed',
    'repository.maintenance': 'Cleanup approved',
    'repository.restore': 'Restore started',
    'run.trigger': 'Backup started',
    'run.cancel': 'Backup cancelled',
    'operation.cancel': 'Operation cancelled',
    'config.reload': 'Configuration reloaded',
  };
  const describe = (e: Schemas['AuditEvent']) => {
    const d = e.detail as Record<string, unknown>;
    const what = ACTIONS[e.action] ?? e.action.replace(/[._]/g, ' ');
    return typeof d?.name === 'string' ? `${what}: ${d.name}` : what;
  };
</script>

<svelte:head><title>Settings · Backups</title></svelte:head>

<div class="page-head"><h1>Settings</h1></div>

{#if !info}
  <Loading />
{:else}
  <div class="grid">
    <section class="card" aria-labelledby="server">
      <h2 id="server">Server</h2>
      <dl class="facts">
        <dt>Version</dt>
        <dd>{info.name} {info.version} (API {info.api_version})</dd>
        <dt>Sign-in</dt>
        <dd>
          {info.auth_mode === 'basic'
            ? 'Administrator password (HTTP Basic)'
            : 'Disabled (no password)'}
        </dd>
        <dt>Configuration</dt>
        <dd>{info.config_read_only ? 'Read-only (managed as code)' : 'Editable here'}</dd>
        <dt>Revision</dt>
        <dd class="mono">{info.config_revision.slice(0, 12)}</dd>
        <dt>Restores go to</dt>
        <dd class="mono">{info.restore_root ?? 'disabled (no restore directory configured)'}</dd>
        {#if sched}
          <dt>Scheduler</dt>
          <dd>
            {sched.ok ? 'Running' : 'Not running'}, {sched.running} running, {sched.queued} waiting; last
            tick <Time at={sched.last_tick_at} />
          </dd>
        {/if}
      </dl>
    </section>

    <section class="card" aria-labelledby="cfg">
      <h2 id="cfg">Configuration file</h2>
      <p>
        Sources and repositories are stored in the server's TOML configuration file. After editing
        it directly, reload it here (or send the server <code>SIGHUP</code>). An invalid file is
        rejected and the current configuration stays active.
      </p>
      <button onclick={reload}><Icon name="refresh-cw" />Reload configuration</button>
      {#if reloadMsg}<p class="notice info small" role="status">{reloadMsg}</p>{/if}
      <ErrorBox error={reloadError} title="The configuration file was rejected." />
    </section>

    <section class="card" aria-labelledby="mon">
      <h2 id="mon">Monitoring</h2>
      <p>For Prometheus, load balancers and automation (same password):</p>
      <ul>
        <li>
          <a href="/metrics" target="_blank" rel="noopener">Prometheus metrics</a> (<code
            >/metrics</code
          >)
        </li>
        <li>
          <a href="/api/v1/health" target="_blank" rel="noopener">Detailed health</a> (<code
            >/api/v1/health</code
          >)
        </li>
        <li><code>/health/live</code>, <code>/health/ready</code> probes</li>
        <li>
          <a href="/api/v1/openapi.json" target="_blank" rel="noopener">OpenAPI description</a>
        </li>
      </ul>
    </section>
  </div>

  <section aria-labelledby="audit">
    <h2 id="audit">Recent changes</h2>
    <ErrorBox error={audit.error} />
    {#if audit.data?.length}
      <div class="card flush">
        <table class="responsive">
          <thead><tr><th>When</th><th>Change</th></tr></thead>
          <tbody>
            {#each audit.data as e (e.id)}
              <tr>
                <td data-label="When"><Time at={e.at} /></td>
                <td data-label="Change">{describe(e)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else if audit.data}
      <div class="card empty"><p>No changes recorded yet.</p></div>
    {/if}
  </section>
{/if}
