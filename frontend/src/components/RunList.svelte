<script lang="ts">
  import Icon from './Icon.svelte';
  import type { Run } from '../lib/api';
  import { backUpNow, cancelRun } from '../lib/actions';
  import { app } from '../lib/app.svelte';
  import { live } from '../lib/events.svelte';
  import { bytes } from '../lib/format';
  import { toApiError } from '../lib/load.svelte';
  import { OP_STATE, RUN_STATE, explainCategory, isActive } from '../lib/status';
  import Badge from './Badge.svelte';
  import Time from './Time.svelte';

  let { runs, sourceId }: { runs: Run[]; sourceId: string } = $props();
  let message = $state('');

  async function act(fn: () => Promise<unknown>, ok: string) {
    try {
      await fn();
      message = ok;
      live.bump();
    } catch (e) {
      message = toApiError(e).message;
    }
  }

  const failedRepos = (r: Run) =>
    r.destinations
      .filter((d) => ['failed', 'interrupted', 'cancelled'].includes(d.state))
      .map((d) => d.repository_id);
</script>

{#if message}<p class="small" role="status">{message}</p>{/if}
{#if runs.length === 0}
  <div class="card empty"><p>No backups have run yet.</p></div>
{:else}
  <div class="card flush">
    <table class="responsive">
      <thead>
        <tr>
          <th>Started</th>
          <th>Result</th>
          <th>Copies</th>
          <th><span class="visually-hidden">Actions</span></th>
        </tr>
      </thead>
      <tbody>
        {#each runs as run (run.id)}
          {@const failed = failedRepos(run)}
          <tr>
            <td data-label="Started">
              <Time at={run.started_at ?? run.created_at} />
              <div class="small muted">{run.trigger === 'manual' ? 'Manual' : 'Scheduled'}</div>
            </td>
            <td data-label="Result">
              <Badge tone={RUN_STATE[run.state].tone} label={RUN_STATE[run.state].label} />
              {#if run.incomplete}
                <div class="small">Some files could not be read.</div>
              {/if}
            </td>
            <td data-label="Copies">
              <ul class="plain">
                {#each run.destinations as op (op.id)}
                  <li>
                    <span>{app.repoName(op.repository_id)}:</span>
                    <Badge tone={OP_STATE[op.state].tone} label={OP_STATE[op.state].label} />
                    {#if op.result?.bytes_added != null && op.state === 'succeeded'}
                      <span class="small muted">{bytes(op.result.bytes_added)} new</span>
                    {/if}
                    {#if op.result?.item_errors}
                      <span class="small">{op.result.item_errors} unreadable</span>
                    {/if}
                    {#if op.error}
                      <div class="small">{explainCategory(op.error.category)}</div>
                    {/if}
                  </li>
                {/each}
              </ul>
            </td>
            <td data-label="">
              <div class="row">
                {#if run.destinations.some((d) => isActive(d.state))}
                  <button onclick={() => act(() => cancelRun(run.id), 'Cancellation requested.')}
                    ><Icon name="x" />Cancel</button
                  >
                {:else if failed.length}
                  <button
                    onclick={() =>
                      act(
                        () => backUpNow(sourceId, failed),
                        `Retrying ${failed.length} failed cop${failed.length === 1 ? 'y' : 'ies'}.`,
                      )}><Icon name="rotate-ccw" />Retry failed</button
                  >
                {/if}
              </div>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}

<style>
  .plain {
    list-style: none;
    margin: 0;
    padding: 0;
  }

  .plain li + li {
    margin-top: 0.25rem;
  }
</style>
