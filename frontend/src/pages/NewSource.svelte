<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { tick } from 'svelte';
  import ErrorBox from '../components/ErrorBox.svelte';
  import RepositoryForm from '../components/RepositoryForm.svelte';
  import RetentionEditor from '../components/RetentionEditor.svelte';
  import ScheduleField from '../components/ScheduleField.svelte';
  import { post, type RepositoryView, type Retention, type Source } from '../lib/api';
  import { backUpNow } from '../lib/actions';
  import { app } from '../lib/app.svelte';
  import { describeCron, describeRetention } from '../lib/format';
  import { toApiError } from '../lib/load.svelte';
  import { navigate } from '../lib/router.svelte';
  import { DEFAULT_BACKUP_CRON } from '../lib/schedule';

  const STEPS = ['Folders', 'Destinations', 'Repository schedules', 'Review'];
  let step = $state(0);
  let heading: HTMLHeadingElement | undefined = $state();

  let name = $state('');
  let paths = $state('');
  let exclude = $state('');
  let selected = $state<string[]>([]);
  let adding = $state(false);
  let timezone = $state(Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC');
  let maxAge = $state('');
  let schedules = $state<Record<string, string | null>>({});
  let retention = $state<Record<string, Retention>>({});
  let runNow = $state(true);
  let error = $state<ReturnType<typeof toApiError> | null>(null);
  let stepError = $state('');
  let busy = $state(false);

  const repos = $derived(app.repositories.data ?? []);
  const lines = (s: string) =>
    s
      .split('\n')
      .map((l) => l.trim())
      .filter(Boolean);

  function retentionFor(id: string): Retention {
    retention[id] ??= { daily: 7, weekly: 4, monthly: 6 };
    return retention[id];
  }

  const cronFor = (id: string) => {
    const cron = schedules[id];
    return cron === undefined ? DEFAULT_BACKUP_CRON : cron;
  };

  async function go(to: number) {
    stepError = '';
    if (to > step) {
      if (step === 0) {
        if (!name.trim()) return void (stepError = 'Give the source a name.');
        const p = lines(paths);
        if (!p.length) return void (stepError = 'Add at least one folder.');
        const bad = p.find((x) => !x.startsWith('/'));
        if (bad)
          return void (stepError = `"${bad}" is not an absolute path (it must start with /).`);
      }
      if (step === 1 && !selected.length)
        return void (stepError = 'Choose at least one repository to keep copies in.');
    }
    if (to >= 2) for (const id of selected) retentionFor(id);
    step = to;
    await tick();
    heading?.focus();
  }

  function created(repo: RepositoryView) {
    adding = false;
    selected = [...selected, repo.id];
    app.refresh();
  }

  // Field errors from the API refer to the request body; map them back to a step.
  const stepOf = (field: string) => (/^(name|paths|exclude)/.test(field) ? 0 : 2);

  async function save() {
    busy = true;
    error = null;
    try {
      const src = await post<Source>('/sources', {
        name: name.trim(),
        paths: lines(paths),
        exclude: lines(exclude),
        timezone,
        max_backup_age: maxAge.trim() || null,
        destinations: selected.map((id) => ({
          repository_id: id,
          retention: retentionFor(id),
          cron: cronFor(id),
          enabled: true,
        })),
      });
      if (runNow) await backUpNow(src.id);
      app.refresh();
      navigate(`/sources/${src.id}`);
    } catch (e) {
      error = toApiError(e);
      if (error.errors[0]) step = Math.min(step, stepOf(error.errors[0].field));
    } finally {
      busy = false;
    }
  }
</script>

<svelte:head><title>Back up a folder · Backups</title></svelte:head>

<div class="page-head">
  <div>
    <p class="small muted"><a href="/">Sources</a> /</p>
    <h1>Back up a folder</h1>
  </div>
</div>

{#if app.readOnly}
  <div class="notice info">Configuration is read-only; sources cannot be added here.</div>
{:else}
  <ol class="steps" aria-label="Steps">
    {#each STEPS as s, i (s)}
      <li aria-current={i === step ? 'step' : undefined}>{s}</li>
    {/each}
  </ol>

  <ErrorBox {error} title="The source could not be saved." />

  <div class="card wizard">
    <h2 tabindex="-1" bind:this={heading}>{STEPS[step]}</h2>

    {#if step === 0}
      <div class="field">
        <label for="ns-name">Name</label>
        <input id="ns-name" bind:value={name} placeholder="Application data" />
      </div>
      <div class="field">
        <label for="ns-paths">Folders to back up</label>
        <textarea
          id="ns-paths"
          bind:value={paths}
          placeholder="/data/apps"
          aria-describedby="ns-paths-hint"
        ></textarea>
        <span class="hint" id="ns-paths-hint"
          >Absolute paths on this server, one per line. In a container, these are the paths of the
          mounted volumes.</span
        >
      </div>
      <div class="field">
        <label for="ns-excl">Exclude <span class="hint">(optional)</span></label>
        <textarea id="ns-excl" bind:value={exclude} placeholder="**/cache/**"></textarea>
        <span class="hint">Glob patterns, one per line.</span>
      </div>
    {:else if step === 1}
      <p>Choose where copies are kept. Two copies in different places survive more failures.</p>
      {#if repos.length}
        <fieldset>
          <legend>Repositories</legend>
          {#each repos as r (r.id)}
            <label class="check">
              <input type="checkbox" bind:group={selected} value={r.id} />
              <span>
                {r.name}
                <span class="small muted mono">{r.location}</span>
                {#if r.credentials.password !== 'ok'}
                  <span class="small bad-text">password unavailable</span>
                {/if}
              </span>
            </label>
          {/each}
        </fieldset>
      {:else}
        <p class="muted">No repositories yet: add one below.</p>
      {/if}
      {#if adding}
        <div class="card nested">
          <h3>New repository</h3>
          <RepositoryForm oncreated={created} oncancel={() => (adding = false)} />
        </div>
      {:else}
        <button onclick={() => (adding = true)}><Icon name="plus" />Add a new repository…</button>
      {/if}
    {:else if step === 2}
      {#each selected as id, i (id)}
        <fieldset>
          <legend>{app.repoName(id)}</legend>
          <ScheduleField
            id="ns-dest-{i}"
            bind:cron={() => cronFor(id), (cron) => (schedules[id] = cron)}
            error={error?.field(`destinations[${i}].cron`)}
          />
          <RetentionEditor id="ns-ret-{i}" bind:value={retention[id]!} />
        </fieldset>
      {/each}
      <div class="field">
        <label for="ns-tz">Time zone</label>
        <input id="ns-tz" bind:value={timezone} aria-invalid={!!error?.field('timezone')} />
        {#if error?.field('timezone')}<span class="error">{error.field('timezone')}</span>{/if}
      </div>
      <div class="field">
        <label for="ns-age">Mark backups overdue after (optional)</label>
        <input id="ns-age" bind:value={maxAge} aria-invalid={!!error?.field('max_backup_age')} />
        <span class="hint">A backup older than this is reported as overdue.</span>
        {#if error?.field('max_backup_age')}<span class="error"
            >{error.field('max_backup_age')}</span
          >{/if}
      </div>
    {:else}
      <dl class="facts">
        <dt>Name</dt>
        <dd>{name}</dd>
        <dt>Folders</dt>
        <dd class="mono">{lines(paths).join(', ')}</dd>
        {#if lines(exclude).length}
          <dt>Exclude</dt>
          <dd class="mono">{lines(exclude).join(', ')}</dd>
        {/if}
        <dt>Time zone</dt>
        <dd>{timezone}</dd>
        <dt>Stale after</dt>
        <dd>{maxAge || 'no limit'}</dd>
        {#each selected as id (id)}
          <dt>{app.repoName(id)}</dt>
          <dd>
            {describeCron(cronFor(id))} ·
            {describeRetention(retention[id] ?? {})}
          </dd>
        {/each}
      </dl>
      <label class="check run-now"
        ><input type="checkbox" bind:checked={runNow} /> Start the first backup now</label
      >
    {/if}

    {#if stepError}<p class="error-text" role="alert">{stepError}</p>{/if}

    <div class="form-actions">
      {#if step > 0}<button onclick={() => go(step - 1)}><Icon name="arrow-left" />Back</button
        >{/if}
      {#if step < STEPS.length - 1}
        <button class="primary" onclick={() => go(step + 1)} disabled={adding}
          >Next<Icon name="arrow-right" /></button
        >
      {:else}
        <button class="primary" onclick={save} disabled={busy}
          ><Icon name="upload-cloud" />Save and back up</button
        >
      {/if}
      <a class="button" href="/">Cancel</a>
    </div>
  </div>
{/if}

<style>
  .wizard {
    max-width: 46rem;
  }

  .wizard h2 {
    margin-top: 0;
  }

  .wizard h2:focus {
    outline: none;
  }

  .nested {
    margin-top: 1rem;
    background: var(--surface-2);
  }

  .run-now {
    margin-top: 1rem;
  }

  .error-text {
    color: var(--bad);
    margin-top: 0.75rem;
  }
</style>
