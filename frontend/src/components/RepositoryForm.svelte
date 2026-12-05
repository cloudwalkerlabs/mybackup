<script lang="ts">
  import { ApiError, newKey, post, type RepositoryView, type Schemas } from '../lib/api';
  import { toApiError } from '../lib/load.svelte';
  import ErrorBox from './ErrorBox.svelte';
  import SecretField from './SecretField.svelte';

  let {
    oncreated,
    oncancel,
    submitLabel = 'Add repository',
  }: {
    oncreated: (repo: RepositoryView) => void;
    oncancel?: () => void;
    submitLabel?: string;
  } = $props();

  const uid = newKey().slice(0, 8);
  let name = $state('');
  let backend = $state<Schemas['BackendKind']>('local');
  let location = $state('');
  let endpoint = $state('');
  let region = $state('');
  let accessKeyId = $state('');
  let s3Secret = $state<Schemas['SecretInput']>({ value: '' });
  let restAuth = $state(true);
  let restUsername = $state('');
  let restPassword = $state<Schemas['SecretInput']>({ value: '' });
  let password = $state<Schemas['SecretInput']>({ value: '' });
  let setUp = $state<'new' | 'existing'>('new');
  let maintenanceCron = $state('0 3 * * 0');
  let checkCron = $state('0 4 * * 6');
  let timezone = $state(Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC');
  let shared = $state(false);
  let error = $state<ApiError | null>(null);
  let busy = $state(false);

  const err = (f: string) => error?.field(f);

  const LOCATION: Record<
    Schemas['BackendKind'],
    { label: string; placeholder: string; hint: string }
  > = {
    local: {
      label: 'Directory',
      placeholder: '/srv/backups/nas',
      hint: 'Absolute path on the server.',
    },
    s3: {
      label: 'Bucket and prefix',
      placeholder: 's3://bucket/prefix',
      hint: 'In the form s3://bucket or s3://bucket/prefix.',
    },
    rest: {
      label: 'Server URL',
      placeholder: 'https://backup.example.com:8000/nas',
      hint: 'The repository URL on the REST server, without "rest:" and without credentials. Use https unless the network is trusted.',
    },
  };

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    error = null;
    try {
      const body: Schemas['NewRepository'] = {
        name: name.trim(),
        backend,
        location: location.trim(),
        password,
        maintenance_cron: shared ? null : maintenanceCron.trim() || null,
        check_cron: checkCron.trim() || null,
        timezone,
        shared,
      };
      if (backend === 's3') {
        body.s3 = {
          endpoint: endpoint.trim(),
          region: region.trim() || null,
          access_key_id: accessKeyId.trim(),
          secret_access_key: s3Secret,
        };
      }
      if (backend === 'rest' && restAuth) {
        body.rest = { username: restUsername.trim(), password: restPassword };
      }
      const repo = await post<RepositoryView>('/repositories', body);
      if (setUp === 'new') {
        // Queued; backups to this repository wait for it.
        await post(`/repositories/${repo.id}/init`, {}, { idempotencyKey: newKey() });
      }
      oncreated(repo);
    } catch (e) {
      error = toApiError(e);
    } finally {
      busy = false;
    }
  }
</script>

<form onsubmit={submit} novalidate>
  <ErrorBox {error} title="The repository could not be added." />
  <div class="field">
    <label for="{uid}-name">Name</label>
    <input id="{uid}-name" bind:value={name} required aria-invalid={!!err('name')} />
    {#if err('name')}<span class="error">{err('name')}</span>{/if}
  </div>

  <fieldset>
    <legend>Storage</legend>
    <div class="row">
      <label class="check"
        ><input type="radio" bind:group={backend} value="local" /> Local directory or mounted disk</label
      >
      <label class="check"
        ><input type="radio" bind:group={backend} value="s3" /> S3-compatible object storage</label
      >
      <label class="check"
        ><input type="radio" bind:group={backend} value="rest" /> Restic REST server</label
      >
    </div>
    <div class="field">
      <label for="{uid}-loc">{LOCATION[backend].label}</label>
      <input
        id="{uid}-loc"
        bind:value={location}
        placeholder={LOCATION[backend].placeholder}
        aria-invalid={!!err('location')}
        aria-describedby="{uid}-loc-hint"
      />
      <span class="hint" id="{uid}-loc-hint">{LOCATION[backend].hint}</span>
      {#if err('location')}<span class="error">{err('location')}</span>{/if}
    </div>
    {#if backend === 's3'}
      <div class="field">
        <label for="{uid}-ep">Endpoint URL</label>
        <input
          id="{uid}-ep"
          bind:value={endpoint}
          placeholder="https://s3.eu-central-1.amazonaws.com"
          aria-invalid={!!err('s3.endpoint')}
        />
        {#if err('s3.endpoint')}<span class="error">{err('s3.endpoint')}</span>{/if}
      </div>
      <div class="field">
        <label for="{uid}-region">Region <span class="hint">(optional)</span></label>
        <input id="{uid}-region" bind:value={region} placeholder="us-east-1" />
      </div>
      <div class="field">
        <label for="{uid}-akid">Access key ID</label>
        <input id="{uid}-akid" bind:value={accessKeyId} aria-invalid={!!err('s3.access_key_id')} />
        {#if err('s3.access_key_id')}<span class="error">{err('s3.access_key_id')}</span>{/if}
      </div>
      <SecretField
        id="{uid}-s3secret"
        label="Secret access key"
        bind:value={s3Secret}
        error={err('s3.secret_access_key') ??
          err('s3.secret_access_key.file') ??
          err('s3.secret_access_key.env')}
      />
    {/if}
    {#if backend === 'rest'}
      <label class="check"
        ><input type="checkbox" bind:checked={restAuth} /> The server requires a username and password</label
      >
      {#if restAuth}
        <div class="field">
          <label for="{uid}-ruser">Username</label>
          <input
            id="{uid}-ruser"
            bind:value={restUsername}
            autocomplete="off"
            aria-invalid={!!err('rest.username')}
          />
          {#if err('rest.username')}<span class="error">{err('rest.username')}</span>{/if}
        </div>
        <SecretField
          id="{uid}-rpw"
          label="Server password"
          bind:value={restPassword}
          error={err('rest.password') ?? err('rest.password.file') ?? err('rest.password.env')}
          hint="Signs in to the REST server. This is not the repository password."
        />
      {/if}
    {/if}
  </fieldset>

  <fieldset>
    <legend>Repository</legend>
    <div class="row">
      <label class="check"
        ><input type="radio" bind:group={setUp} value="new" /> Create a new repository here</label
      >
      <label class="check"
        ><input type="radio" bind:group={setUp} value="existing" /> Use an existing Restic/Rustic repository</label
      >
    </div>
    <SecretField
      id="{uid}-pw"
      label="Repository password"
      bind:value={password}
      error={err('password') ?? err('password.file') ?? err('password.env')}
      hint="Encrypts the backups. Keep a copy somewhere safe: without it the backups cannot be restored."
    />
  </fieldset>

  <details>
    <summary>Maintenance and advanced options</summary>
    <div class="field">
      <label for="{uid}-tz">Time zone for schedules</label>
      <input id="{uid}-tz" bind:value={timezone} aria-invalid={!!err('timezone')} />
      {#if err('timezone')}<span class="error">{err('timezone')}</span>{/if}
    </div>
    <div class="field">
      <label for="{uid}-mc"
        >Cleanup schedule <span class="hint">(cron, empty for manual)</span></label
      >
      <input
        id="{uid}-mc"
        bind:value={maintenanceCron}
        disabled={shared}
        aria-invalid={!!err('maintenance_cron')}
      />
      {#if err('maintenance_cron')}<span class="error">{err('maintenance_cron')}</span>{/if}
    </div>
    <div class="field">
      <label for="{uid}-cc"
        >Integrity check schedule <span class="hint">(cron, empty for manual)</span></label
      >
      <input id="{uid}-cc" bind:value={checkCron} aria-invalid={!!err('check_cron')} />
      {#if err('check_cron')}<span class="error">{err('check_cron')}</span>{/if}
    </div>
    <label class="check">
      <input type="checkbox" bind:checked={shared} />
      <span
        >Other programs also write to this repository. Old snapshots are then never cleaned up
        automatically.</span
      >
    </label>
  </details>

  <div class="form-actions">
    <button type="submit" class="primary" disabled={busy}>{submitLabel}</button>
    {#if oncancel}<button type="button" onclick={oncancel}>Cancel</button>{/if}
  </div>
</form>
