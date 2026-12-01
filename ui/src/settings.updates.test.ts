import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { UpdateStatus } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      ...real.api,
      getUpdateStatus: m(), checkForUpdate: m(), setUpdateCheck: m(), dismissUpdate: m(), installUpdate: m(), openReleasePage: m(),
    },
  };
});

const { api } = await import('./api');
const { createUpdateSettings } = await import('./settings/updates');
const { setLanguage } = await import('./i18n');

const settle = () => new Promise((r) => setTimeout(r, 0));
const status = (over: Partial<UpdateStatus> = {}): UpdateStatus => ({
  current: '0.1.0', enabled: true, available: null, notes: null, dismissed: false,
  install_kind: 'self_update', last_checked: null, error: null, release_url: 'https://x.test/r', ...over,
});

beforeEach(() => {
  vi.resetAllMocks();
  setLanguage('de');
});
afterEach(() => setLanguage('de'));

async function open(s: UpdateStatus) {
  vi.mocked(api.getUpdateStatus).mockResolvedValue(s);
  const page = createUpdateSettings();
  document.body.replaceChildren(page.root);
  await settle();
  return page.root;
}

test('shows the version and the switch state', async () => {
  const root = await open(status());
  expect(root.textContent).toContain('Aktuelle Version: 0.1.0');
  expect(root.textContent).toContain('Automatisch nach Updates suchen');
  expect(root.querySelector<HTMLInputElement>('#set-update-check')!.checked).toBe(true);
});

test('the switch calls set_update_check', async () => {
  const root = await open(status());
  vi.mocked(api.setUpdateCheck).mockResolvedValue(status({ enabled: false }));
  const box = root.querySelector<HTMLInputElement>('#set-update-check')!;
  box.checked = false;
  box.dispatchEvent(new Event('change'));
  await settle();
  expect(api.setUpdateCheck).toHaveBeenCalledWith(false);
  expect(box.checked).toBe(false);
});

test('check now shows the found version', async () => {
  const root = await open(status());
  vi.mocked(api.checkForUpdate).mockResolvedValue(status({ available: '0.2.0', last_checked: 1_800_000_000 }));
  root.querySelector<HTMLButtonElement>('#update-check-now')!.click();
  await settle();
  expect(api.checkForUpdate).toHaveBeenCalled();
  expect(root.textContent).toContain('Version 0.2.0 verfügbar');
  expect(root.textContent).toContain('Zuletzt geprüft:');
});

test('up to date and error states', async () => {
  const root = await open(status({ last_checked: 1_800_000_000 }));
  expect(root.textContent).toContain('Mailbrain ist aktuell.');
  vi.mocked(api.checkForUpdate).mockResolvedValue(status({ error: { code: 'update_check_failed' }, last_checked: 1_800_000_000 }));
  root.querySelector<HTMLButtonElement>('#update-check-now')!.click();
  await settle();
  expect(root.textContent).toContain('Suche nach Updates fehlgeschlagen.');
  expect(root.textContent).not.toContain('Mailbrain ist aktuell.');
});

test('the page is English', async () => {
  setLanguage('en');
  const root = await open(status({ available: '0.2.0' }));
  expect(root.textContent).toContain('Current version: 0.1.0');
  expect(root.textContent).toContain('Check for updates automatically');
  expect(root.textContent).toContain('Version 0.2.0 available');
  expect(root.querySelector('#update-check-now')!.textContent).toBe('Check now');
});
