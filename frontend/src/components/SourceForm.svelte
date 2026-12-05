<script lang="ts">
  import { patch, type Source } from '../lib/api';
  import { app } from '../lib/app.svelte';
  import { toApiError } from '../lib/load.svelte';
  import ErrorBox from './ErrorBox.svelte';
  import ScheduleField from './ScheduleField.svelte';

  let {
    source,
    ifMatch,
    onsaved,
  }: { source: Source; ifMatch: string | null; onsaved: () => void } = $props();

  // The form edits its own copy (it keeps what was saved; the revision prop stays current).
  // svelte-ignore state_referenced_locally
  let name = $state(source.name);
  // svelte-ignore state_referenced_locally
  let paths = $state(source.paths.join('\n'));
  // svelte-ignore state_referenced_locally
  let exclude = $state((source.exclude ?? []).join('\n'));
  // svelte-ignore state_referenced_locally
  let cron = $state<string | null>(source.cron ?? null);
  // svelte-ignore state_referenced_locally
  let timezone = $state(source.timezone ?? 'UTC');
  // svelte-ignore state_referenced_locally
  let maxAge = $state(source.max_backup_age ?? '');
  // svelte-ignore state_referenced_locally
  let enabled = $state(source.enabled ?? true);
  let error = $state<ReturnType<typeof toApiError> | null>(null);
  let saved = $state(false);
  let busy = $state(false);

  const lines = (s: string) =>
    s
      .split('\n')
      .map((l) => l.trim())
      .filter(Boolean);
  const err = (f: string) =>
    error?.errors.find((e) => e.field === f || e.field.startsWith(`${f}[`))?.message;

  async function save(e: SubmitEvent) {
    e.preventDefault();
    error = null;
    saved = false;
    busy = true;
    try {
      await patch(
        `/sources/${source.id}`,
        {
          name: name.trim(),
          paths: lines(paths),
          exclude: lines(exclude),
          cron,
          timezone: timezone.trim(),
          max_backup_age: maxAge.trim() || null,
          enabled,
        },
        { ifMatch },
      );
      saved = true;
      onsaved();
    } catch (err) {
      error = toApiError(err);
    } finally {
      busy = false;
    }
  }
</script>

<form onsubmit={save} novalidate>
  <fieldset disabled={app.readOnly} class="bare">
    <ErrorBox {error} title="Not saved." />
    <div class="field">
      <label for="sf-name">Name</label>
      <input id="sf-name" bind:value={name} aria-invalid={!!err('name')} />
      {#if err('name')}<span class="error">{err('name')}</span>{/if}
    </div>
    <div class="field">
      <label for="sf-paths">Folders <span class="hint">(one absolute path per line)</span></label>
      <textarea id="sf-paths" bind:value={paths} aria-invalid={!!err('paths')}></textarea>
      {#if err('paths')}<span class="error">{err('paths')}</span>{/if}
    </div>
    <div class="field">
      <label for="sf-excl">Exclude <span class="hint">(glob patterns, one per line)</span></label>
      <textarea
        id="sf-excl"
        bind:value={exclude}
        placeholder="**/cache/**"
        aria-invalid={!!err('exclude')}
      ></textarea>
      {#if err('exclude')}<span class="error">{err('exclude')}</span>{/if}
    </div>
    <ScheduleField id="sf-sched" bind:cron error={err('cron')} />
    <div class="field">
      <label for="sf-tz">Time zone</label>
      <input id="sf-tz" bind:value={timezone} aria-invalid={!!err('timezone')} />
      {#if err('timezone')}<span class="error">{err('timezone')}</span>{/if}
    </div>
    <div class="field">
      <label for="sf-age">Expected backup interval</label>
      <input
        id="sf-age"
        bind:value={maxAge}
        placeholder="e.g. 30h"
        aria-invalid={!!err('max_backup_age')}
      />
      <span class="hint"
        >A copy older than this is reported stale. Leave empty for no limit (not recommended).</span
      >
      {#if err('max_backup_age')}<span class="error">{err('max_backup_age')}</span>{/if}
    </div>
    <label class="check"><input type="checkbox" bind:checked={enabled} /> Backups enabled</label>
    {#if !app.readOnly}
      <div class="form-actions">
        <button type="submit" class="primary" disabled={busy}>Save settings</button>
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
