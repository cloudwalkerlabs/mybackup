<script lang="ts">
  import RepositoryForm from '../components/RepositoryForm.svelte';
  import { app } from '../lib/app.svelte';
  import { navigate } from '../lib/router.svelte';
</script>

<svelte:head><title>Add repository · Backups</title></svelte:head>

<div class="page-head">
  <div>
    <p class="small muted"><a href="/repositories">Repositories</a> /</p>
    <h1>Add repository</h1>
  </div>
</div>
{#if app.readOnly}
  <div class="notice info">Configuration is read-only; repositories cannot be added here.</div>
{:else}
  <div class="card form-card">
    <RepositoryForm
      oncreated={(r) => {
        app.refresh();
        navigate(`/repositories/${r.id}`);
      }}
      oncancel={() => history.back()}
    />
  </div>
{/if}

<style>
  .form-card {
    max-width: 46rem;
  }
</style>
