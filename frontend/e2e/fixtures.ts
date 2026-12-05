import AxeBuilder from '@axe-core/playwright';
import { test as base, expect, type Page } from '@playwright/test';
import path from 'node:path';

export const dir = process.env.BM_E2E_DIR!;
export const data = (p = '') => path.join(dir, 'data', p);

/** Fails the test on CSP violations, uncaught errors and console errors. */
export const test = base.extend<{ page: Page }>({
  page: async ({ page }, use) => {
    const problems: string[] = [];
    page.on('pageerror', (e) => problems.push(`pageerror: ${e.message}`));
    page.on('console', (m) => {
      // Failed requests the test provokes on purpose show up as console errors.
      if (m.type() === 'error' && !/status of (4|5)\d\d/.test(m.text())) {
        problems.push(`console: ${m.text()}`);
      }
    });
    await page.addInitScript(() => {
      document.addEventListener('securitypolicyviolation', (e) =>
        console.error(`CSP violation: ${e.violatedDirective} ${e.blockedURI}`),
      );
    });
    await use(page);
    expect(problems, 'browser errors').toEqual([]);
  },
});

export { expect };

/** No serious or critical WCAG A/AA violations on the current page. */
export async function expectAccessible(page: Page) {
  const r = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21aa']).analyze();
  const bad = r.violations.filter((v) => v.impact === 'serious' || v.impact === 'critical');
  expect(bad.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`)).toEqual(
    [],
  );
}

/** From the Sources page, open a source's Settings tab. */
export async function openSettings(page: Page, name: string) {
  await page.getByRole('link', { name, exact: true }).click();
  await page
    .getByRole('navigation', { name: 'Source sections' })
    .getByRole('link', { name: 'Settings' })
    .click();
}
