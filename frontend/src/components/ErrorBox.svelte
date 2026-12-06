<script lang="ts">
  import type { ApiError } from '../lib/api';
  import Icon from './Icon.svelte';
  let { error, title }: { error: ApiError | null | undefined; title?: string } = $props();
</script>

{#if error}
  <div class="notice bad with-icon" role="alert">
    <Icon name="circle-alert" />
    <div>
      <strong>{title ?? 'Something went wrong.'}</strong>
      {error.message}
      {#if error.status === 401}
        Reload the page to sign in again.
      {/if}
      {#if error.errors.length}
        <ul>
          {#each error.errors as e (e.field + e.message)}
            <li><code>{e.field}</code>: {e.message}</li>
          {/each}
        </ul>
      {/if}
    </div>
  </div>
{/if}
