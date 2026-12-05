<script lang="ts">
  import type { Tone } from '../lib/status';
  let { tone, label }: { tone: Tone; label: string } = $props();
</script>

<span class="badge tone-{tone}">{label}</span>
