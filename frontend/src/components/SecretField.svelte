<script lang="ts">
  import type { SecretInput } from '../lib/api';

  let {
    id,
    label,
    value = $bindable(),
    error,
    hint,
  }: {
    id: string;
    label: string;
    value: SecretInput;
    error?: string;
    hint?: string;
  } = $props();

  let mode = $state<'value' | 'file' | 'env'>(
    value.file != null ? 'file' : value.env != null ? 'env' : 'value',
  );
  let text = $state(value.value ?? value.file ?? value.env ?? '');

  $effect(() => {
    value = { [mode]: text } as SecretInput;
  });
</script>

<div class="field">
  <span class="row spread">
    <label for={id}>{label}</label>
    <select aria-label="{label}: how to provide it" bind:value={mode} class="secret-mode">
      <option value="value">Enter it here</option>
      <option value="file">File on the server</option>
      <option value="env">Environment variable</option>
    </select>
  </span>
  <input
    {id}
    type={mode === 'value' ? 'password' : 'text'}
    autocomplete={mode === 'value' ? 'new-password' : 'off'}
    bind:value={text}
    placeholder={mode === 'file'
      ? '/run/secrets/repository-password'
      : mode === 'env'
        ? 'VARIABLE_NAME'
        : ''}
    aria-invalid={!!error}
    aria-describedby="{id}-hint"
  />
  <span class="hint" id="{id}-hint">
    {#if mode === 'value'}
      Stored by the server in a private file in its state directory; it is never shown again.
    {:else if mode === 'file'}
      Absolute path of a file the server can read.
    {:else}
      Name of an environment variable of the server process.
    {/if}
    {hint ?? ''}
  </span>
  {#if error}<span class="error">{error}</span>{/if}
</div>

<style>
  .secret-mode {
    width: auto;
    padding: 0.2rem 0.4rem;
    font-size: 0.85rem;
  }
</style>
