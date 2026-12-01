import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { AccountStatus } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  return { ...real, api: { getLanguage: vi.fn(), onStatus: vi.fn(), getStatus: vi.fn() } };
});

const { api } = await import('./api');
const { startApp } = await import('./start');
const { createView } = await import('./view');
const { setLanguage, getLanguage } = await import('./i18n');

afterEach(() => setLanguage('de'));
beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(api.onStatus).mockResolvedValue(() => {});
  vi.mocked(api.getStatus).mockResolvedValue([]);
});

test('an unreadable language still starts the app in the default language', async () => {
  vi.mocked(api.getLanguage).mockRejectedValue('boom');
  const app = document.createElement('div');
  await startApp(app, createView(app));
  expect(getLanguage()).toBe('de');
  expect(api.onStatus).toHaveBeenCalled();
  expect(api.getStatus).toHaveBeenCalled();
  expect(app.querySelector('form.card')).not.toBeNull();
});

test('the saved language is applied before the first render', async () => {
  vi.mocked(api.getLanguage).mockResolvedValue({ setting: 'en', effective: 'en', system: 'en' });
  const app = document.createElement('div');
  await startApp(app, createView(app));
  expect(getLanguage()).toBe('en');
});

test('a failing status shows the error line', async () => {
  vi.mocked(api.getLanguage).mockResolvedValue({ setting: 'de', effective: 'de', system: 'de' });
  vi.mocked(api.getStatus).mockRejectedValue('x');
  const app = document.createElement('div');
  await startApp(app, createView(app));
  expect(app.querySelector('[role="alert"]')!.textContent).toBe('Der Status konnte nicht geladen werden.');
});
