<script lang="ts">
  import Icon from './Icon.svelte';
  import { post, type Schemas } from '../lib/api';
  import { live } from '../lib/events.svelte';
  import { bytes, count, dateTime, describeRetention, shortId } from '../lib/format';
  import { toApiError } from '../lib/load.svelte';
  import Badge from './Badge.svelte';
  import ErrorBox from './ErrorBox.svelte';
  import Loading from './Loading.svelte';

  let { repositoryId, shared }: { repositoryId: string; shared: boolean } = $props();

  let preview = $state<Schemas['MaintenancePreview'] | null>(null);
  let error = $state<ReturnType<typeof toApiError> | null>(null);
  let queued = $state('');
  let busy = $state(false);

  async function load() {
    error = null;
    preview = null;
    queued = '';
    try {
      preview = await post(`/repositories/${repositoryId}/maintenance/preview`, { prune: !shared });
    } catch (e) {
      error = toApiError(e);
    }
  }

  $effect(() => {
    void load();
  });

  async function apply() {
    if (!preview) return;
    busy = true;
    error = null;
    try {
      await post(`/repositories/${repositoryId}/maintenance`, {
        forget: preview.forget,
        prune: !shared,
      });
      queued = 'Cleanup queued. Follow it under Activity.';
      live.bump();
    } catch (e) {
      error = toApiError(e);
    } finally {
      busy = false;
    }
  }
</script>

<section class="card" aria-labelledby="preview-title">
  <h2 id="preview-title">Cleanup preview</h2>
  <ErrorBox {error} title="Cleanup preview failed." />
  {#if !preview && !error}
    <Loading label="Reading the repository…" />
  {:else if preview}
    <p>
      {#if preview.forget.length}
        <strong>{count(preview.forget.length, 'snapshot')} would be removed</strong> according to
        the retention settings; {preview.kept} kept.
      {:else}
        No snapshot would be removed; {preview.kept} kept.
      {/if}
      {#if preview.unmanaged}
        {count(preview.unmanaged, 'snapshot')} not created by a configured source {preview.unmanaged ===
        1
          ? 'is'
          : 'are'} never removed.
      {/if}
    </p>
    {#if preview.prune}
      <p>
        Freeing space: about {bytes(preview.prune.bytes_unused)} unused; {count(
          preview.prune.packs_marked,
          'pack',
        )} would be marked and deleted after {preview.prune.keep_delete}.
      </p>
    {/if}
    {#each preview.notices as n (n.code)}
      <p class="notice warn small">{n.message}</p>
    {/each}

    {#each preview.sources as s (s.source_id)}
      <details open={s.snapshots.some((x) => !x.keep)}>
        <summary>
          {s.source_name}: {count(s.snapshots.filter((x) => !x.keep).length, 'snapshot')} to remove of
          {s.snapshot_count}
          {#if !s.applied}<Badge tone="muted" label="not managed here" />{/if}
        </summary>
        <p class="small muted">{describeRetention(s.retention)}</p>
        <table class="responsive">
          <thead><tr><th>Snapshot</th><th>Time</th><th>Decision</th></tr></thead>
          <tbody>
            {#each s.snapshots as d (d.snapshot_id)}
              <tr>
                <td data-label="Snapshot" class="mono">{shortId(d.snapshot_id)}</td>
                <td data-label="Time">{dateTime(d.time)}</td>
                <td data-label="Decision">
                  <Badge tone={d.keep ? 'ok' : 'warn'} label={d.keep ? 'Keep' : 'Remove'} />
                  <span class="small muted">{d.reasons.join(', ')}</span>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </details>
    {/each}

    {#if queued}
      <p class="notice info" role="status">{queued}</p>
    {:else}
      <div class="form-actions">
        <button
          class="primary"
          disabled={busy || preview.blocked || (!preview.forget.length && shared)}
          onclick={apply}
          >{preview.forget.length
            ? `Remove ${count(preview.forget.length, 'snapshot')}${shared ? '' : ' and free space'}`
            : 'Free unused space'}</button
        >
        <button onclick={load}><Icon name="refresh-cw" />Refresh preview</button>
      </div>
      <p class="small muted">
        Only the snapshots listed here are removed, and only if the policy still selects them when
        the cleanup runs. Backups of this repository wait while it runs.
      </p>
    {/if}
  {/if}
</section>
