<script lang="ts">
  import { tick } from 'svelte';
  import Badge from './components/Badge.svelte';
  import { app } from './lib/app.svelte';
  import { live } from './lib/events.svelte';
  import { router } from './lib/router.svelte';
  import { STATUS } from './lib/status';
  import Activity from './pages/Activity.svelte';
  import Browse from './pages/Browse.svelte';
  import NewSource from './pages/NewSource.svelte';
  import NotFound from './pages/NotFound.svelte';
  import Repositories from './pages/Repositories.svelte';
  import RepositoryDetail from './pages/RepositoryDetail.svelte';
  import NewRepository from './pages/NewRepository.svelte';
  import Restore from './pages/Restore.svelte';
  import Settings from './pages/Settings.svelte';
  import SourceDetail from './pages/SourceDetail.svelte';
  import Sources from './pages/Sources.svelte';

  const nav = [
    {
      href: '/',
      label: 'Sources',
      match: ['sources', 'source', 'source-new', 'browse', 'restore'],
    },
    { href: '/activity', label: 'Activity', match: ['activity'] },
    {
      href: '/repositories',
      label: 'Repositories',
      match: ['repositories', 'repository', 'repository-new'],
    },
    { href: '/settings', label: 'Settings', match: ['settings'] },
  ];

  const route = $derived(router.route);
  let main: HTMLElement | undefined = $state();
  let first = true;

  live.start();
  app.refresh();

  $effect(() => {
    void live.changes;
    if (live.changes) {
      void app.health.reload();
      void app.repositories.reload();
    }
  });

  // Move focus to the new page for keyboard and screen reader users.
  $effect(() => {
    void route;
    if (first) {
      first = false;
      return;
    }
    void tick().then(() => main?.focus());
  });

  const health = $derived(app.health.data);
</script>

<a class="skip-link" href="#main">Skip to content</a>

{#if app.info.data?.auth_mode === 'insecure'}
  <div class="banner bad" role="alert">
    Authentication is disabled (insecure mode). Anyone who can reach this server can read and
    restore all backups.
  </div>
{/if}
{#if app.info.data?.config_read_only}
  <div class="banner info">
    Configuration is managed outside this interface (read-only mode); editing is disabled.
  </div>
{/if}

<header class="top">
  <div class="top-inner">
    <a href="/" class="brand">Backups</a>
    <nav aria-label="Main">
      <ul>
        {#each nav as item (item.href)}
          <li>
            <a href={item.href} aria-current={item.match.includes(route.name) ? 'page' : undefined}
              >{item.label}</a
            >
          </li>
        {/each}
      </ul>
    </nav>
    {#if health}
      <a href="/" class="overall" aria-label="Overall: {STATUS[health.status].label}">
        <Badge tone={STATUS[health.status].tone} label={STATUS[health.status].label} />
      </a>
    {/if}
  </div>
</header>

<main id="main" tabindex="-1" bind:this={main} class="page">
  {#if route.name === 'sources'}
    <Sources />
  {:else if route.name === 'source-new'}
    <NewSource />
  {:else if route.name === 'source'}
    {#key route.params.id}<SourceDetail id={route.params.id!} />{/key}
  {:else if route.name === 'activity'}
    <Activity />
  {:else if route.name === 'repositories'}
    <Repositories />
  {:else if route.name === 'repository-new'}
    <NewRepository />
  {:else if route.name === 'repository'}
    {#key route.params.id}<RepositoryDetail id={route.params.id!} />{/key}
  {:else if route.name === 'browse'}
    <Browse query={route.query} />
  {:else if route.name === 'restore'}
    <Restore query={route.query} />
  {:else if route.name === 'settings'}
    <Settings />
  {:else}
    <NotFound />
  {/if}
</main>

<style>
  .top {
    background: var(--surface);
    border-bottom: 1px solid var(--border);
  }

  .top-inner {
    max-width: 1100px;
    margin: 0 auto;
    padding: 0 1rem;
    display: flex;
    align-items: center;
    gap: 1.25rem;
    min-height: 3.25rem;
  }

  .brand {
    font-weight: 800;
    color: var(--text);
    text-decoration: none;
  }

  nav {
    flex: 1;
    overflow-x: auto;
  }

  nav ul {
    display: flex;
    gap: 0.25rem;
    list-style: none;
    margin: 0;
    padding: 0;
  }

  nav a {
    display: block;
    padding: 0.85rem 0.6rem;
    color: var(--muted);
    text-decoration: none;
    border-bottom: 3px solid transparent;
    white-space: nowrap;
  }

  nav a:hover {
    color: var(--text);
  }

  nav a[aria-current='page'] {
    color: var(--text);
    border-bottom-color: var(--accent);
    font-weight: 600;
  }

  .overall {
    text-decoration: none;
  }

  main:focus {
    outline: none;
  }

  @media (max-width: 600px) {
    .top-inner {
      flex-wrap: wrap;
      gap: 0 1rem;
      padding-top: 0.5rem;
    }

    nav {
      order: 3;
      flex-basis: 100%;
    }

    .overall {
      margin-left: auto;
    }
  }
</style>
