<script lang="ts">
  import { describeCron } from '../lib/format';
  import { fromCron, toCron, type Schedule } from '../lib/schedule';

  let {
    id,
    cron = $bindable(),
    error,
  }: { id: string; cron: string | null; error?: string } = $props();

  let s = $state<Schedule>(fromCron(cron));
  const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];

  $effect(() => {
    cron = toCron(s);
  });
</script>

<div class="field">
  <label for="{id}-preset">Schedule</label>
  <div class="row">
    <select id="{id}-preset" bind:value={s.preset} class="auto">
      <option value="daily">Every day</option>
      <option value="weekly">Every week</option>
      <option value="every6h">Every 6 hours</option>
      <option value="hourly">Every hour</option>
      <option value="manual">Only when started manually</option>
      <option value="custom">Custom (cron)</option>
    </select>
    {#if s.preset === 'weekly'}
      <label class="visually-hidden" for="{id}-day">Day of week</label>
      <select id="{id}-day" bind:value={s.day} class="auto">
        {#each DAYS as d, i (d)}<option value={i}>on {d}</option>{/each}
      </select>
    {/if}
    {#if s.preset === 'daily' || s.preset === 'weekly'}
      <label class="visually-hidden" for="{id}-time">Time of day</label>
      <input id="{id}-time" type="time" bind:value={s.time} class="auto" />
    {/if}
  </div>
  {#if s.preset === 'custom'}
    <label class="visually-hidden" for="{id}-cron">Cron expression</label>
    <input
      id="{id}-cron"
      class="mono"
      bind:value={s.custom}
      placeholder="minute hour day-of-month month day-of-week"
      aria-invalid={!!error}
    />
  {/if}
  <span class="hint">{describeCron(cron)}</span>
  {#if error}<span class="error">{error}</span>{/if}
</div>

<style>
  .auto {
    width: auto;
  }
</style>
