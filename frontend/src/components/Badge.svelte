<script lang="ts">
  import { TONE_ICON } from '../lib/icons';
  import type { Tone } from '../lib/status';
  import Icon from './Icon.svelte';
  let { tone, label }: { tone: Tone; label: string } = $props();
</script>

<span class="badge tone-{tone}"><Icon name={TONE_ICON[tone]} />{label}</span>
