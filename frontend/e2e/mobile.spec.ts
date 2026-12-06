// Small touch screens: everything reachable, nothing wider than the viewport.
import { expect, expectAccessible, openSettings, test } from './fixtures';

const pages = ['/', '/activity', '/repositories', '/settings', '/sources/new'];

for (const url of pages) {
  test(`mobile layout ${url}`, async ({ page }) => {
    await page.goto(url);
    await expect(page.getByRole('navigation', { name: 'Main' })).toBeVisible();
    await expect(page.locator('h1')).toBeVisible();
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
    );
    expect(overflow).toBeLessThanOrEqual(0);
    await expectAccessible(page);
  });
}

test('mobile: source card actions and copy table are usable', async ({ page }) => {
  await page.goto('/');
  const card = page.getByRole('article', { name: 'Documents' });
  await expect(
    card.getByRole('button', { name: 'Back up now for Documents to Local disk' }),
  ).toBeVisible();
  await expect(
    card.getByRole('button', { name: 'Back up now for Documents to Offsite' }),
  ).toBeVisible();
  await openSettings(page, 'Documents');
  // The copies table collapses into labelled rows.
  await expect(
    page.getByRole('table').first().getByRole('link', { name: 'Local disk' }),
  ).toBeVisible();
  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
  );
  expect(overflow).toBeLessThanOrEqual(0);
});
