<script lang="ts">
  import Icon from './Icon.svelte';
  import { backUpNow } from '../lib/actions';
  import { live } from '../lib/events.svelte';
  import { toApiError } from '../lib/load.svelte';

  let {
    sourceId,
    sourceName,
    repositoryId,
    repositoryName,
    disabled,
    retry = false,
  }: {
    sourceId: string;
    sourceName: string;
    repositoryId: string;
    repositoryName: string;
    disabled: boolean;
    retry?: boolean;
  } = $props();

  let busy = $state(false);
  let message = $state('');
  let failed = $state(false);
  const label = $derived(retry ? 'Try again' : 'Back up now');

  async function run() {
    busy = true;
    message = '';
    try {
      message = await backUpNow(sourceId, [repositoryId]);
      failed = false;
      live.bump();
    } catch (e) {
      message = toApiError(e).message;
      failed = true;
    } finally {
      busy = false;
    }
  }
</script>

<div class="row">
  <button
    type="button"
    disabled={disabled || busy}
    onclick={run}
    aria-label="{label} for {sourceName} to {repositoryName}"
    ><Icon name={retry ? 'rotate-ccw' : 'upload-cloud'} />{label}</button
  >
  {#if message}<span class="small muted" class:failed role="status">{message}</span>{/if}
</div>

<style>
  .row {
    margin-top: 0.5rem;
  }

  .failed {
    color: var(--bad);
  }
</style>
