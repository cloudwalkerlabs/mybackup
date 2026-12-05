<script lang="ts">
  import { patch, type RepositoryView, type Schemas, type SecretInput } from '../lib/api';
  import { app } from '../lib/app.svelte';
  import { toApiError } from '../lib/load.svelte';
  import ErrorBox from './ErrorBox.svelte';
  import SecretField from './SecretField.svelte';

  let {
    repository,
    ifMatch,
    onsaved,
  }: { repository: RepositoryView; ifMatch: string | null; onsaved: () => void } = $props();

  // svelte-ignore state_referenced_locally
  const r = repository;
  let name = $state(r.name);
  let maintenanceCron = $state(r.maintenance_cron ?? '');
  let checkCron = $state(r.check_cron ?? '');
  let checkReadData = $state(r.check_read_data ?? false);
  let timezone = $state(r.timezone ?? 'UTC');
  let keepDelete = $state(r.keep_delete ?? '48h');
  let shared = $state(r.shared ?? false);
  let changePassword = $state(false);
  let password = $state<SecretInput>({ value: '' });
  let changeS3 = $state(false);
  let accessKeyId = $state(r.s3?.access_key_id ?? '');
  let s3Secret = $state<SecretInput>({ value: '' });
  let restMode = $state<'keep' | 'change' | 'remove'>('keep');
  let restUsername = $state(r.rest?.username ?? '');
  let restPassword = $state<SecretInput>({ value: '' });
  let error = $state<ReturnType<typeof toApiError> | null>(null);
  let saved = $state(false);

  const err = (f: string) =>
    error?.errors.find((e) => e.field === f || e.field.startsWith(`${f}.`))?.message;

  async function save(e: SubmitEvent) {
    e.preventDefault();
    error = null;
    saved = false;
    const body: Schemas['RepositoryPatch'] = {
      name: name.trim(),
      maintenance_cron: shared ? null : maintenanceCron.trim() || null,
      check_cron: checkCron.trim() || null,
      check_read_data: checkReadData,
      timezone: timezone.trim(),
      keep_delete: keepDelete.trim(),
      shared,
    };
    if (changePassword) body.password = password;
    if (changeS3 && r.s3) {
      body.s3_access_key_id = accessKeyId.trim();
      body.s3_secret_access_key = s3Secret;
    }
    if (restMode === 'change') {
      body.rest_username = restUsername.trim();
      body.rest_password = restPassword;
    } else if (restMode === 'remove') {
      body.remove_rest_auth = true;
    }
    try {
      await patch(`/repositories/${r.id}`, body, { ifMatch });
      saved = true;
      app.refresh();
      onsaved();
    } catch (x) {
      error = toApiError(x);
    }
  }
</script>

<form onsubmit={save} novalidate>
  <fieldset disabled={app.readOnly} class="bare">
    <ErrorBox {error} title="Not saved." />
    <div class="field">
      <label for="rs-name">Name</label>
      <input id="rs-name" bind:value={name} aria-invalid={!!err('name')} />
      {#if err('name')}<span class="error">{err('name')}</span>{/if}
    </div>
    <div class="field">
      <label for="rs-mc">Cleanup schedule <span class="hint">(cron, empty for manual)</span></label>
      <input
        id="rs-mc"
        class="mono"
        bind:value={maintenanceCron}
        disabled={shared}
        aria-invalid={!!err('maintenance_cron')}
      />
      {#if err('maintenance_cron')}<span class="error">{err('maintenance_cron')}</span>{/if}
    </div>
    <div class="field">
      <label for="rs-cc"
        >Integrity check schedule <span class="hint">(cron, empty for manual)</span></label
      >
      <input id="rs-cc" class="mono" bind:value={checkCron} aria-invalid={!!err('check_cron')} />
      {#if err('check_cron')}<span class="error">{err('check_cron')}</span>{/if}
    </div>
    <label class="check"
      ><input type="checkbox" bind:checked={checkReadData} /> Scheduled checks also read all stored data</label
    >
    <div class="field">
      <label for="rs-tz">Time zone for schedules</label>
      <input id="rs-tz" bind:value={timezone} aria-invalid={!!err('timezone')} />
      {#if err('timezone')}<span class="error">{err('timezone')}</span>{/if}
    </div>
    <div class="field">
      <label for="rs-kd">Deletion delay</label>
      <input id="rs-kd" bind:value={keepDelete} aria-invalid={!!err('keep_delete')} />
      <span class="hint"
        >Unused data is deleted only after this delay, protecting backups that are still running.</span
      >
      {#if err('keep_delete')}<span class="error">{err('keep_delete')}</span>{/if}
    </div>
    <label class="check"
      ><input type="checkbox" bind:checked={shared} /> Other programs also write to this repository (no
      automatic cleanup)</label
    >

    <fieldset>
      <legend>Credentials</legend>
      <label class="check"
        ><input type="checkbox" bind:checked={changePassword} /> Change how the password is provided</label
      >
      {#if changePassword}
        <SecretField
          id="rs-pw"
          label="Repository password"
          bind:value={password}
          error={err('password')}
        />
      {/if}
      {#if r.s3}
        <label class="check"
          ><input type="checkbox" bind:checked={changeS3} /> Change the S3 access key</label
        >
        {#if changeS3}
          <div class="field">
            <label for="rs-akid">Access key ID</label>
            <input id="rs-akid" bind:value={accessKeyId} />
          </div>
          <SecretField
            id="rs-s3"
            label="Secret access key"
            bind:value={s3Secret}
            error={err('s3_secret_access_key') ?? err('s3.secret_access_key')}
          />
        {/if}
      {/if}
      {#if r.backend === 'rest'}
        <div class="row" role="radiogroup" aria-label="REST server sign-in">
          <label class="check"
            ><input type="radio" bind:group={restMode} value="keep" /> Keep the server sign-in</label
          >
          <label class="check"
            ><input type="radio" bind:group={restMode} value="change" />
            {r.rest
              ? 'Change the server username and password'
              : 'Add a server username and password'}</label
          >
          {#if r.rest}
            <label class="check"
              ><input type="radio" bind:group={restMode} value="remove" /> The server no longer requires
              a sign-in</label
            >
          {/if}
        </div>
        {#if restMode === 'change'}
          <div class="field">
            <label for="rs-ruser">Username</label>
            <input
              id="rs-ruser"
              bind:value={restUsername}
              autocomplete="off"
              aria-invalid={!!(err('rest_username') ?? err('rest.username'))}
            />
            {#if err('rest_username') ?? err('rest.username')}<span class="error"
                >{err('rest_username') ?? err('rest.username')}</span
              >{/if}
          </div>
          <SecretField
            id="rs-rpw"
            label="Server password"
            bind:value={restPassword}
            error={err('rest_password') ?? err('rest.password') ?? err('rest')}
          />
        {/if}
      {/if}
    </fieldset>

    {#if !app.readOnly}
      <div class="form-actions">
        <button type="submit" class="primary">Save settings</button>
        {#if saved}<span role="status" class="muted">Saved.</span>{/if}
      </div>
    {/if}
  </fieldset>
</form>

<style>
  .bare {
    border: none;
    padding: 0;
    margin: 0;
  }
</style>
