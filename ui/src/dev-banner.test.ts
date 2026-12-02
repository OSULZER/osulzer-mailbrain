import { beforeEach, expect, test, vi } from 'vitest';
import type { BuildInfo } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  return { ...real, api: { ...real.api, getBuildInfo: vi.fn() } };
});

const { api } = await import('./api');
const { mountDevBanner } = await import('./dev-banner');
const { setLanguage } = await import('./i18n');

const settle = () => new Promise((r) => setTimeout(r, 0));

beforeEach(() => {
  vi.mocked(api.getBuildInfo).mockReset();
  setLanguage('de');
});

async function mount(info: BuildInfo | Error) {
  vi.mocked(api.getBuildInfo).mockImplementation(() =>
    info instanceof Error ? Promise.reject(info) : Promise.resolve(info),
  );
  const host = document.createElement('div');
  const banner = mountDevBanner(host);
  await settle();
  return { host, banner };
}

test('warns when a dev build has the release identity', async () => {
  const { host } = await mount({ dev: true, release_identity: true });
  expect(host.textContent).toBe('Dev-Build mit der Release-Identität – bitte mit pnpm app:dev starten');
  expect(host.querySelector('[role="alert"]')).not.toBeNull();
  setLanguage('en');
  expect(host.textContent).toBe('Dev build with the release identity — start it with pnpm app:dev');
});

test.each([
  [{ dev: true, release_identity: false }],
  [{ dev: false, release_identity: true }],
  [{ dev: false, release_identity: false }],
])('shows nothing for %j', async (info) => {
  const { host } = await mount(info);
  expect(host.textContent).toBe('');
});

test('shows nothing when the query fails', async () => {
  const { host } = await mount(new Error('x'));
  expect(host.textContent).toBe('');
});
