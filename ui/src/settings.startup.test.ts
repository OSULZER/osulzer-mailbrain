import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { AutostartStatus } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return { ...real, api: { ...real.api, getAutostart: m(), setAutostart: m() } };
});

const { api } = await import('./api');
const { createStartupSettings } = await import('./settings/startup');
const { setLanguage } = await import('./i18n');

const settle = () => new Promise((r) => setTimeout(r, 0));
const status = (over: Partial<AutostartStatus> = {}): AutostartStatus => ({ enabled: true, available: true, ...over });

beforeEach(() => {
  vi.resetAllMocks();
  setLanguage('de');
});
afterEach(() => setLanguage('de'));

async function open(s: AutostartStatus) {
  vi.mocked(api.getAutostart).mockResolvedValue(s);
  const page = createStartupSettings();
  document.body.replaceChildren(page.root);
  await settle();
  return page.root;
}

const box = (root: HTMLElement) => root.querySelector<HTMLInputElement>('#set-autostart')!;

test('shows the switch state and the tray line', async () => {
  const root = await open(status());
  expect(root.textContent).toContain('Beim Anmelden starten');
  expect(root.textContent).toContain('Infobereich');
  expect(box(root).checked).toBe(true);
  expect(box(root).disabled).toBe(false);
  expect(root.querySelector<HTMLElement>('#set-autostart-note')!.hidden).toBe(true);
});

test('the switch calls set_autostart', async () => {
  const root = await open(status());
  vi.mocked(api.setAutostart).mockResolvedValue(status({ enabled: false }));
  box(root).checked = false;
  box(root).dispatchEvent(new Event('change'));
  await settle();
  expect(api.setAutostart).toHaveBeenCalledWith(false);
  expect(box(root).checked).toBe(false);
});

test('a failed switch shows the error and the real state', async () => {
  const root = await open(status({ enabled: false }));
  vi.mocked(api.setAutostart).mockRejectedValue({ code: 'autostart_failed' });
  box(root).checked = true;
  box(root).dispatchEvent(new Event('change'));
  await settle();
  expect(root.textContent).toContain('Der Start beim Anmelden konnte nicht geändert werden.');
  expect(box(root).checked).toBe(false);
});

test('not available: the switch is disabled with the note', async () => {
  const root = await open(status({ enabled: false, available: false }));
  expect(box(root).disabled).toBe(true);
  const note = root.querySelector<HTMLElement>('#set-autostart-note')!;
  expect(note.hidden).toBe(false);
  expect(note.textContent).toBe('Nur in der installierten App verfügbar.');
  expect(box(root).getAttribute('aria-describedby')).toBe('set-autostart-note');
});

test('the page is English', async () => {
  setLanguage('en');
  const root = await open(status({ available: false }));
  expect(root.textContent).toContain('Start at login');
  expect(root.textContent).toContain('Available in the installed app only.');
  expect(root.textContent).toContain('tray');
});

test('the menu lists Start right after the language', async () => {
  const { createSettingsMenu } = await import('./settings/page');
  const menu = createSettingsMenu(() => {});
  menu.setAccount(null);
  const ids = [...menu.nav.querySelectorAll<HTMLButtonElement>('button[data-page]')].map((b) => b.dataset.page);
  expect(ids.slice(0, 3)).toEqual(['language', 'startup', 'updates']);
  expect(menu.nav.querySelector('#set-nav-startup')!.textContent).toBe('Start');
  setLanguage('en');
  const en = createSettingsMenu(() => {});
  en.setAccount(null);
  expect(en.nav.querySelector('#set-nav-startup')!.textContent).toBe('Startup');
});
