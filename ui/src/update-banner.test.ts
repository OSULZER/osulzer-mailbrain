import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { UpdateStatus } from './api';

let pushed: ((s: UpdateStatus) => void) | null = null;
vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      ...real.api,
      getUpdateStatus: m(), dismissUpdate: m(), installUpdate: m(), openReleasePage: m(),
      onUpdateAvailable: vi.fn((cb: (s: UpdateStatus) => void) => {
        pushed = cb;
        return Promise.resolve(() => { pushed = null; });
      }),
    },
  };
});

const { api } = await import('./api');
const { mountUpdateBanner } = await import('./update-banner');
const { setLanguage } = await import('./i18n');

const settle = () => new Promise((r) => setTimeout(r, 0));
const status = (over: Partial<UpdateStatus> = {}): UpdateStatus => ({
  current: '0.1.0', enabled: true, available: '0.2.0', notes: null, dismissed: false,
  install_kind: 'self_update', last_checked: 1, error: null, release_url: 'https://x.test/r', ...over,
});

beforeEach(() => {
  vi.mocked(api.getUpdateStatus).mockReset();
  vi.mocked(api.dismissUpdate).mockReset();
  vi.mocked(api.installUpdate).mockReset();
  vi.mocked(api.openReleasePage).mockReset();
  pushed = null;
  setLanguage('de');
  document.body.replaceChildren();
});
afterEach(() => setLanguage('de'));

async function mount(s: UpdateStatus) {
  vi.mocked(api.getUpdateStatus).mockResolvedValue(s);
  const host = document.createElement('div');
  document.body.append(host);
  const banner = mountUpdateBanner(host);
  await settle();
  return { host, banner };
}

test('appears only for an available, not dismissed version', async () => {
  expect((await mount(status({ available: null }))).host.textContent).toBe('');
  expect((await mount(status({ dismissed: true }))).host.textContent).toBe('');
  const { host } = await mount(status());
  expect(host.textContent).toContain('Version 0.2.0 verfügbar');
  expect(host.querySelector('#update-install')!.textContent).toBe('Jetzt installieren');
});

test('an event shows and filters the same way', async () => {
  const { host } = await mount(status({ available: null }));
  pushed!(status({ dismissed: true }));
  expect(host.textContent).toBe('');
  pushed!(status({ error: { code: 'update_check_failed' }, available: null }));
  expect(host.textContent).toBe('');
  pushed!(status());
  expect(host.textContent).toContain('Version 0.2.0 verfügbar');
});

test('later dismisses that version and hides the notice', async () => {
  const { host } = await mount(status());
  vi.mocked(api.dismissUpdate).mockResolvedValue(status({ dismissed: true }));
  host.querySelector<HTMLButtonElement>('#update-dismiss')!.click();
  await settle();
  expect(api.dismissUpdate).toHaveBeenCalledWith('0.2.0');
  expect(host.textContent).toBe('');
});

test('install locks the button and shows the progress text', async () => {
  const { host } = await mount(status());
  vi.mocked(api.installUpdate).mockReturnValue(new Promise(() => {}));
  host.querySelector<HTMLButtonElement>('#update-install')!.click();
  await settle();
  expect(api.installUpdate).toHaveBeenCalled();
  expect(host.textContent).toContain('Update wird installiert …');
  expect(host.querySelector<HTMLButtonElement>('#update-install')!.disabled).toBe(true);
});

test('a failed install shows the error and unlocks', async () => {
  const { host } = await mount(status());
  vi.mocked(api.installUpdate).mockRejectedValue({ code: 'update_install_failed' });
  host.querySelector<HTMLButtonElement>('#update-install')!.click();
  await settle();
  expect(host.textContent).toContain('Update konnte nicht installiert werden.');
  expect(host.querySelector<HTMLButtonElement>('#update-install')!.disabled).toBe(false);
});

test('download_page installs get the page button instead', async () => {
  const { host } = await mount(status({ install_kind: 'download_page' }));
  expect(host.querySelector('#update-install')).toBeNull();
  const open = host.querySelector<HTMLButtonElement>('#update-download-page')!;
  expect(open.textContent).toBe('Zur Download-Seite');
  vi.mocked(api.openReleasePage).mockResolvedValue(undefined);
  open.click();
  await settle();
  expect(api.openReleasePage).toHaveBeenCalled();
});

test('the notice follows a language switch', async () => {
  const { host } = await mount(status());
  setLanguage('en');
  expect(host.textContent).toContain('Version 0.2.0 available');
  expect(host.querySelector('#update-dismiss')!.textContent).toBe('Later');
});
