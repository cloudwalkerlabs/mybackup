<script lang="ts">
  import { dateTime, relative } from '../lib/format';
  import { clock } from '../lib/clock.svelte';

  let { at, absolute = false }: { at: string | null | undefined; absolute?: boolean } = $props();
</script>

{#if at}
  <time datetime={at} title={dateTime(at)}>{absolute ? dateTime(at) : relative(at, clock.now)}</time
  >
{:else}
  <span class="muted">never</span>
{/if}
