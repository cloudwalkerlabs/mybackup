<script lang="ts">
  import type { Retention } from '../lib/api';
  import { RETENTION_KEYS, describeRetention } from '../lib/format';

  let { value = $bindable(), id }: { value: Retention; id: string } = $props();

  const LABELS: Record<(typeof RETENTION_KEYS)[number], string> = {
    last: 'Latest',
    hourly: 'Hourly',
    daily: 'Daily',
    weekly: 'Weekly',
    monthly: 'Monthly',
    yearly: 'Yearly',
  };

  function set(k: (typeof RETENTION_KEYS)[number], v: string) {
    const n = v === '' ? null : Math.max(0, Math.floor(Number(v)));
    value = { ...value, [k]: n || null };
  }
</script>

<fieldset>
  <legend>Snapshots to keep</legend>
  <div class="row">
    {#each RETENTION_KEYS as k (k)}
      <div class="field">
        <label for="{id}-{k}">{LABELS[k]}</label>
        <input
          id="{id}-{k}"
          type="number"
          min="0"
          inputmode="numeric"
          value={value[k] ?? ''}
          oninput={(e) => set(k, e.currentTarget.value)}
        />
      </div>
    {/each}
  </div>
  <p class="small muted">
    {describeRetention(value)}. The newest successful snapshot is always kept, and snapshots from
    other sources or other programs are never removed.
  </p>
</fieldset>
