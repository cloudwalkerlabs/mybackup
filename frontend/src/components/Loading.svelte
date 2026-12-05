<script lang="ts">
  let { label = 'Loading…' }: { label?: string } = $props();
</script>

<p class="loading" role="status">{label}</p>
