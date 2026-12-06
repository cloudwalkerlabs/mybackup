// End-to-end: every user requirement through the UI against the real API (PLAN.md §14 M5).
import fs from 'node:fs';
import path from 'node:path';
import { data, dir, expect, expectAccessible, openSettings, test } from './fixtures';

test.describe.configure({ mode: 'serial' });

test('empty state explains what to do and is accessible', async ({ page }) => {
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Nothing is backed up yet' })).toBeVisible();
  await expectAccessible(page);
  await page.getByRole('link', { name: 'Repositories' }).click();
  await expect(page.getByRole('heading', { name: 'No repositories yet' })).toBeVisible();
});

test('wizard: back up a folder with a new repository and run the first backup', async ({
  page,
}) => {
  await page.goto('/');
  await page.getByRole('link', { name: 'Back up a folder' }).first().click();

  // Step 1: validation happens before moving on.
  await page.getByRole('button', { name: 'Next' }).click();
  await expect(page.getByRole('alert')).toHaveText('Give the source a name.');
  await page.getByLabel('Name').fill('Documents');
  await page.getByLabel('Folders to back up').fill('relative/path');
  await page.getByRole('button', { name: 'Next' }).click();
  await expect(page.getByRole('alert')).toContainText('not an absolute path');
  await page.getByLabel('Folders to back up').fill(`${data('docs')}\n${data('media')}`);
  await page.getByLabel('Exclude').fill('**/*.tmp');
  await expectAccessible(page);
  await page.getByRole('button', { name: 'Next' }).click();

  // Step 2: create a repository inline.
  await expect(page.getByRole('heading', { name: 'Destinations' })).toBeFocused();
  await page.getByRole('button', { name: 'Add a new repository…' }).click();
  await page.getByLabel('Name', { exact: true }).fill('Local disk');
  await page.getByRole('textbox', { name: 'Directory' }).fill(path.join(dir, 'repos/local'));
  await page.getByLabel('Repository password', { exact: true }).fill('repo-secret-1');
  await page.getByRole('button', { name: 'Add repository' }).click();
  await expect(page.getByRole('checkbox', { name: /Local disk/ })).toBeChecked();
  await page.getByRole('button', { name: 'Next' }).click();

  // Step 3: schedule and retention.
  await page
    .getByRole('group', { name: 'Local disk' })
    .getByLabel('Schedule')
    .selectOption('daily');
  await page.getByLabel('Time of day').fill('03:15');
  await expect(page.getByText('Daily at 03:15', { exact: true })).toBeVisible();
  await page.getByLabel('Daily').fill('10');
  await page.getByRole('button', { name: 'Next' }).click();

  // Step 4: review and save.
  await expect(page.getByText('Keep 10 daily, 4 weekly, 6 monthly')).toBeVisible();
  await page.getByRole('button', { name: 'Save and back up' }).click();

  await expect(page.getByRole('heading', { level: 1, name: 'Documents' })).toBeVisible();
  const localBackup = page
    .getByRole('list', { name: 'Repositories', exact: true })
    .getByRole('listitem')
    .filter({ hasText: 'Local disk' });
  await expect(localBackup).toContainText('Succeeded', { timeout: 45_000 });

  // The password value is stored by the server, not in the config file.
  const config = fs.readFileSync(path.join(dir, 'state/config.toml'), 'utf8');
  expect(config).not.toContain('repo-secret-1');
  expect(config).toContain('/secrets/');
  await expectAccessible(page);
});

test('repositories show independent schedules and outcomes, and manual backups target one copy', async ({
  page,
}) => {
  // A second repository whose storage has not been set up: backups to it fail.
  await page.goto('/repositories/new');
  await page.getByLabel('Name', { exact: true }).fill('Offsite');
  await page.getByRole('textbox', { name: 'Directory' }).fill(path.join(dir, 'repos/offsite'));
  await page.getByLabel('Use an existing Restic/Rustic repository').check();
  await page.getByLabel('Repository password', { exact: true }).fill('repo-secret-2');
  await page.getByRole('button', { name: 'Add repository' }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'Offsite' })).toBeVisible();
  const offsiteId = new URL(page.url()).pathname.split('/').at(-1);

  await page.goto('/');
  await openSettings(page, 'Documents');
  await page.getByRole('button', { name: 'Add destination' }).click();
  const dialog = page.getByRole('dialog', { name: 'Add destination' });
  await dialog.getByLabel('Repository').selectOption({ label: 'Offsite' });
  await dialog.getByLabel('Schedule', { exact: true }).selectOption('every6h');
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog).toBeHidden();
  const offsite = page.getByRole('row', { name: /Offsite/ }).first();
  await expect(offsite).toContainText('Every 6 hours');
  const local = page.getByRole('row', { name: /Local disk/ }).first();
  await expect(local).toContainText('Daily at 03:15');

  await page.getByRole('button', { name: 'Edit destination Offsite' }).click();
  const edit = page.getByRole('dialog', { name: 'Edit destination' });
  await expect(edit.getByLabel('Schedule', { exact: true })).toHaveValue('every6h');
  await edit.getByLabel('Schedule', { exact: true }).selectOption('hourly');
  await edit.getByRole('button', { name: 'Save' }).click();
  await expect(offsite).toContainText('Every hour');
  await expect(local).toContainText('Daily at 03:15');

  const trigger = async (label: string) => {
    const [response] = await Promise.all([
      page.waitForResponse((r) => r.request().method() === 'POST' && r.url().endsWith('/runs')),
      page.getByRole('button', { name: label, exact: true }).click(),
    ]);
    expect(response.status()).toBe(202);
    return (await response.json()).run.destinations;
  };

  await page.goto('/');
  const card = page.getByRole('article', { name: 'Documents' });
  const localBackup = card.getByRole('listitem').filter({ hasText: 'Local disk' });
  const offsiteBackup = card.getByRole('listitem').filter({ hasText: 'Offsite' });
  const offsiteRun = await trigger('Back up now for Documents to Offsite');
  expect(offsiteRun).toEqual([expect.objectContaining({ repository_id: offsiteId })]);
  await expect(offsiteBackup.getByRole('status')).toHaveText('Backup queued.');
  await expect(localBackup.getByRole('status')).toHaveCount(0);
  await expect(offsiteBackup).toContainText('Failed');
  await expect(localBackup).toContainText('Succeeded');
  await expect(localBackup).toContainText('scanned');
  await expect(localBackup).toContainText('Next');
  await expect(offsiteBackup).toContainText('Next');
  await expectAccessible(page);

  await card.getByRole('link', { name: 'Documents', exact: true }).click();
  const offsiteOverview = page
    .getByRole('list', { name: 'Repositories', exact: true })
    .getByRole('listitem')
    .filter({ hasText: 'Offsite' });
  await expect(offsiteOverview.getByText('Failed', { exact: true })).toBeVisible({
    timeout: 45_000,
  });
  await expect(page.getByText('has not been set up yet').first()).toBeVisible();
  const localHref = await page
    .getByRole('link', { name: 'Local disk', exact: true })
    .getAttribute('href');
  const localRun = await trigger('Back up now for Documents to Local disk');
  expect(localRun).toEqual([
    expect.objectContaining({ repository_id: localHref?.split('/').at(-1) }),
  ]);

  // Fix it: set up the repository, then retry only the failed copy.
  await page.getByRole('link', { name: 'Repositories' }).click();
  await page.getByRole('link', { name: 'Offsite' }).click();
  await page.getByRole('button', { name: 'Test connection' }).click();
  await expect(page.getByText('Connection test failed.')).toBeVisible();
  await page.getByRole('button', { name: 'Set up repository' }).click();
  await expect(page.getByText('Repository setup queued.')).toBeVisible();
  await expect(page.getByRole('cell', { name: 'Repository setup' })).toBeVisible();
  await expect(
    page.getByRole('row', { name: /Repository setup/ }).getByText('Succeeded'),
  ).toBeVisible({ timeout: 30_000 });

  await page.goto('/');
  await page.getByRole('link', { name: 'Documents', exact: true }).click();
  await page.getByRole('link', { name: 'History' }).click();
  await page.getByRole('button', { name: 'Retry failed' }).first().click();
  await expect(page.getByText('Retrying 1 failed copy.')).toBeVisible();
  // The retry run only touched the failed destination.
  const latest = page.getByRole('table').first().getByRole('row').nth(1);
  await expect(latest).toContainText('Offsite');
  await expect(latest).toContainText('Succeeded', { timeout: 45_000 });
  await expect(latest).not.toContainText('Local disk');
});

test('wizard configures a different schedule for each selected repository', async ({ page }) => {
  await page.goto('/sources/new');
  await page.getByLabel('Name', { exact: true }).fill('Photos');
  await page.getByLabel('Folders to back up').fill(data('media'));
  await page.getByRole('button', { name: 'Next' }).click();
  await page.getByRole('checkbox', { name: /Local disk/ }).check();
  await page.getByRole('checkbox', { name: /Offsite/ }).check();
  await page.getByRole('button', { name: 'Next' }).click();
  const local = page.getByRole('group', { name: 'Local disk' });
  const offsite = page.getByRole('group', { name: 'Offsite' });
  await local.getByLabel('Schedule').selectOption('hourly');
  await offsite.getByLabel('Time of day').fill('23:30');
  await expect(local.getByText('Every hour at :00')).toBeVisible();
  await expect(offsite.getByText('Daily at 23:30')).toBeVisible();
  await page.getByRole('button', { name: 'Next' }).click();
  await expect(page.getByRole('definition').filter({ hasText: 'Every hour at :00' })).toBeVisible();
  await expect(page.getByRole('definition').filter({ hasText: 'Daily at 23:30' })).toBeVisible();
});

test('browse a snapshot, download a file and restore a selection', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('link', { name: 'Browse backups of Documents' }).click();
  await expect(page.getByLabel('Snapshot')).toBeEnabled();
  await expectAccessible(page);

  // Walk down the snapshot's absolute path to the docs folder.
  for (const part of data('docs').split('/').filter(Boolean)) {
    await page.getByRole('link', { name: `${part}/`, exact: true }).click();
  }
  await expect(page.getByRole('cell', { name: 'readme.txt', exact: true })).toBeVisible();
  await expect(page.getByText('(non-UTF-8 name)')).toBeVisible();

  const [download] = await Promise.all([
    page.waitForEvent('download'),
    page.getByRole('link', { name: 'Download readme.txt' }).click(),
  ]);
  expect(download.suggestedFilename()).toBe('readme.txt');
  expect(fs.readFileSync((await download.path())!, 'utf8')).toBe('hello from the e2e test\n');

  // Back and forward keep working with browser history.
  await page.getByRole('link', { name: 'nested/' }).click();
  await expect(page.getByRole('cell', { name: 'report.csv', exact: true })).toBeVisible();
  await page.goBack();
  await expect(page.getByRole('cell', { name: 'readme.txt', exact: true })).toBeVisible();

  await page.getByLabel('Select readme.txt for restore').check();
  await page.getByLabel('Select nested for restore').check();
  await page.getByRole('link', { name: 'Restore 2 selected items' }).click();

  await page.getByLabel('Folder name').fill('incident-1');
  await page.getByRole('button', { name: 'Review' }).click();
  await expect(page.getByText(/^2 files \(/)).toBeVisible();
  await expectAccessible(page);
  await page.getByRole('button', { name: 'Restore 2 files' }).click();
  await expect(page.getByText(/Restored 2 files/)).toBeVisible({ timeout: 30_000 });

  const restored = path.join(dir, 'restore/incident-1', data('docs'));
  expect(fs.readFileSync(path.join(restored, 'readme.txt'), 'utf8')).toBe(
    'hello from the e2e test\n',
  );
  expect(fs.readFileSync(path.join(restored, 'nested/report.csv'), 'utf8')).toBe('a,b\n1,2\n');

  // Restoring again into the same folder stops unless overwriting is chosen.
  await page.goBack();
  await page.getByLabel('Select readme.txt for restore').check();
  await page.getByLabel('Select nested for restore').check();
  await page.getByRole('link', { name: 'Restore 2 selected items' }).click();
  await page.getByLabel('Folder name').fill('incident-1');
  await page.getByRole('button', { name: 'Review' }).click();
  await expect(page.getByText('This restore cannot run:')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Restore 2 files' })).toBeDisabled();
});

test('repository cleanup preview, approval and integrity check', async ({ page }) => {
  await page.goto('/repositories');
  await page.getByRole('link', { name: 'Local disk' }).click();
  await expect(page.getByText('available')).toBeVisible();
  await page.getByRole('button', { name: 'Preview cleanup…' }).click();
  const preview = page.getByRole('region', { name: 'Cleanup preview' });
  await expect(preview.getByText(/No snapshot would be removed; \d+ kept/)).toBeVisible();
  await expect(preview.getByText('Documents: 0 snapshots to remove of 2')).toBeVisible();
  await expectAccessible(page);
  await preview.getByRole('button', { name: 'Free unused space' }).click();
  await expect(preview.getByText('Cleanup queued.')).toBeVisible();
  await expect(
    page.getByRole('row', { name: /Free unused space/ }).getByText('Succeeded'),
  ).toBeVisible({
    timeout: 30_000,
  });

  await page.getByRole('button', { name: 'Check integrity' }).click();
  const dialog = page.getByRole('dialog', { name: 'Check Local disk?' });
  await dialog.getByRole('button', { name: 'Start check' }).click();
  await expect(
    page.getByRole('row', { name: /Integrity check/ }).getByText('Succeeded'),
  ).toBeVisible({
    timeout: 30_000,
  });
});

test('activity lists operations in human language with filters', async ({ page }) => {
  await page.goto('/activity');
  await expect(
    page.getByRole('heading', { name: /Backup of Documents to Local disk/ }).first(),
  ).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Restore from Local disk' })).toBeVisible();
  await page.getByRole('button', { name: 'Problems' }).click();
  await expect(page.getByRole('heading', { name: 'Backup of Documents to Offsite' })).toBeVisible();
  await expect(page.getByText('has not been set up yet').first()).toBeVisible();
  await page.getByText('Details').first().click();
  await expect(page.getByText('not_initialized').first()).toBeVisible();
  await expectAccessible(page);
  await page.getByRole('button', { name: 'In progress' }).click();
  await expect(page.getByText('Nothing is running or waiting.')).toBeVisible();
});

test('settings: server info, reload and audit trail', async ({ page }) => {
  await page.goto('/settings');
  await expect(page.getByText('Administrator password (HTTP Basic)')).toBeVisible();
  await expect(page.getByText(path.join(dir, 'restore'))).toBeVisible();
  await page.getByRole('button', { name: 'Reload configuration' }).click();
  await expect(page.getByText('The configuration file has not changed.')).toBeVisible();
  await expect(page.getByText('Source added: Documents')).toBeVisible();
  await expectAccessible(page);
});

test('edits are validated by the API and shown next to the field', async ({ page }) => {
  await page.goto('/');
  await openSettings(page, 'Documents');
  await page.getByLabel('Time zone').fill('Mars/Olympus');
  await page.getByRole('button', { name: 'Save settings' }).click();
  await expect(page.getByText('unknown IANA time zone').first()).toBeVisible();
  await page.getByLabel('Time zone').fill('Europe/Berlin');
  await page.getByRole('button', { name: 'Save settings' }).click();
  await expect(page.getByText('Saved.')).toBeVisible();
});

test('keyboard: skip link, navigation and dialogs work without a mouse', async ({ page }) => {
  await page.goto('/');
  await page.keyboard.press('Tab');
  await expect(page.getByRole('link', { name: 'Skip to content' })).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(page.locator('#main')).toBeFocused();

  // Reach the Activity link by keyboard and open it.
  await page.getByRole('link', { name: 'Activity' }).focus();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { level: 1, name: 'Activity' })).toBeVisible();
  await expect(page.locator('#main')).toBeFocused();

  // Dialogs trap focus and close with Escape.
  await page.goto('/repositories');
  await page.getByRole('link', { name: 'Local disk' }).focus();
  await page.keyboard.press('Enter');
  await page.getByRole('button', { name: 'Check integrity' }).focus();
  await page.keyboard.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Check Local disk?' });
  await expect(dialog).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
});

test('a Restic REST server repository keeps its sign-in out of the URL', async ({ page }) => {
  await page.goto('/repositories/new');
  await page.getByLabel('Name', { exact: true }).fill('Backup server');
  await page.getByLabel('Restic REST server').check();
  const url = page.getByRole('textbox', { name: 'Server URL' });
  await url.fill('https://alice:pw@backup.example:8000/nas');
  await page.getByLabel('Use an existing Restic/Rustic repository').check();
  await page.getByRole('textbox', { name: 'Username', exact: true }).fill('alice');
  await page.getByLabel('Server password', { exact: true }).fill('rest-http-secret-e2e');
  await page.getByLabel('Repository password', { exact: true }).fill('repo-secret-3');
  await page.getByRole('button', { name: 'Add repository' }).click();
  await expect(page.getByText('must not contain credentials').first()).toBeVisible();

  await url.fill('https://backup.example:8000/nas');
  await page.getByRole('button', { name: 'Add repository' }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'Backup server' })).toBeVisible();
  await expect(page.getByText('Restic REST server')).toBeVisible();
  await expect(page.getByText('alice', { exact: true })).toBeVisible();

  const config = fs.readFileSync(path.join(dir, 'state/config.toml'), 'utf8');
  expect(config).not.toContain('rest-http-secret-e2e');
  expect(config).toContain('backend = "rest"');
  await expectAccessible(page);
});
