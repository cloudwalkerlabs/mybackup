<script lang="ts">
  import { onMount } from 'svelte';
  import { patch, post, type Destination, type RepositoryView, type Retention } from '../lib/api';
  import { toApiError } from '../lib/load.svelte';
  import { DEFAULT_BACKUP_CRON } from '../lib/schedule';
  import ErrorBox from './ErrorBox.svelte';
  import RetentionEditor from './RetentionEditor.svelte';
  import ScheduleField from './ScheduleField.svelte';

  let {
    sourceId,
    destination,
    repositories,
    ifMatch,
    onclose,
  }: {
    sourceId: string;
    destination: Destination | null;
    repositories: RepositoryView[];
    ifMatch: string | null;
    onclose: (saved: boolean) => void;
  } = $props();

  // Form state starts from the destination being edited.
  // svelte-ignore state_referenced_locally
  let repositoryId = $state(destination?.repository_id ?? repositories[0]?.id ?? '');
  // svelte-ignore state_referenced_locally
  let retention = $state<Retention>(
    destination ? { ...destination.retention } : { daily: 7, weekly: 4, monthly: 6 },
  );
  // svelte-ignore state_referenced_locally
  let cron = $state<string | null>(destination ? (destination.cron ?? null) : DEFAULT_BACKUP_CRON);
  // svelte-ignore state_referenced_locally
  let maxAge = $state(destination?.max_backup_age ?? '');
  // svelte-ignore state_referenced_locally
  let enabled = $state(destination?.enabled ?? true);
  let error = $state<ReturnType<typeof toApiError> | null>(null);
  let dialog: HTMLDialogElement | undefined = $state();

  onMount(() => dialog?.showModal());

  async function save(e: SubmitEvent) {
    e.preventDefault();
    error = null;
    try {
      if (destination) {
        await patch(
          `/sources/${sourceId}/destinations/${destination.repository_id}`,
          { retention, cron, max_backup_age: maxAge.trim() || null, enabled },
          { ifMatch },
        );
      } else {
        await post(
          `/sources/${sourceId}/destinations`,
          {
            repository_id: repositoryId,
            retention,
            cron,
            max_backup_age: maxAge.trim() || null,
            enabled,
          },
          { ifMatch },
        );
      }
      dialog?.close();
      onclose(true);
    } catch (err) {
      error = toApiError(err);
    }
  }
</script>

<dialog bind:this={dialog} onclose={() => onclose(false)} aria-labelledby="dest-title">
  <form onsubmit={save}>
    <h2 id="dest-title">{destination ? 'Edit destination' : 'Add destination'}</h2>
    <ErrorBox {error} title="Not saved." />
    {#if !destination}
      <div class="field">
        <label for="dest-repo">Repository</label>
        <select id="dest-repo" bind:value={repositoryId}>
          {#each repositories as r (r.id)}<option value={r.id}>{r.name}</option>{/each}
        </select>
      </div>
    {/if}
    <ScheduleField id="dest-schedule" bind:cron error={error?.field('cron')} />
    <RetentionEditor id="dest-ret" bind:value={retention} />
    <div class="field">
      <label for="dest-age">Mark backup overdue after <span class="hint">(optional)</span></label>
      <input
        id="dest-age"
        bind:value={maxAge}
        placeholder="inherit from source, e.g. 30h"
        aria-invalid={!!error?.field('max_backup_age')}
      />
      <span class="hint">A backup older than this is reported as overdue.</span>
      {#if error?.field('max_backup_age')}<span class="error">{error.field('max_backup_age')}</span
        >{/if}
    </div>
    <label class="check"><input type="checkbox" bind:checked={enabled} /> Enabled</label>
    <div class="form-actions">
      <button type="submit" class="primary">Save</button>
      <button type="button" onclick={() => dialog?.close()}>Cancel</button>
    </div>
  </form>
</dialog>
