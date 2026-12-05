<script lang="ts">
  import type { Snippet } from 'svelte';

  let {
    title,
    confirmLabel = 'Confirm',
    danger = false,
    onconfirm,
    children,
    open = $bindable(false),
  }: {
    title: string;
    confirmLabel?: string;
    danger?: boolean;
    onconfirm: () => void | Promise<void>;
    children?: Snippet;
    open?: boolean;
  } = $props();

  let dialog: HTMLDialogElement | undefined = $state();
  let busy = $state(false);

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) dialog.showModal();
    if (!open && dialog.open) dialog.close();
  });

  async function confirm() {
    busy = true;
    try {
      await onconfirm();
    } finally {
      busy = false;
      open = false;
    }
  }
</script>

<dialog bind:this={dialog} onclose={() => (open = false)} aria-labelledby="confirm-title">
  <h2 id="confirm-title">{title}</h2>
  {@render children?.()}
  <div class="form-actions">
    <button type="button" class={danger ? 'danger' : 'primary'} disabled={busy} onclick={confirm}
      >{confirmLabel}</button
    >
    <button type="button" onclick={() => (open = false)}>Cancel</button>
  </div>
</dialog>
