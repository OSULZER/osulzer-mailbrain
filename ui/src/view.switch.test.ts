import { beforeEach, expect, test, vi } from 'vitest';
import type { AccountStatus } from './api';

const homeDispose = vi.fn();
const homeUpdate = vi.fn();
const settingsDispose = vi.fn();
const settingsUpdate = vi.fn();

vi.mock('./api', () => ({ api: { getStatus: vi.fn() } }));
vi.mock('./home', () => ({
  mountHome: vi.fn((root: HTMLElement) => {
    const p = document.createElement('p');
    p.id = 'home';
    root.append(p);
    return { update: homeUpdate, dispose: homeDispose };
  }),
}));
vi.mock('./settings', () => ({
  mountSettings: vi.fn((panel: HTMLElement) => {
    const p = document.createElement('p');
    p.id = 'settings';
    panel.append(p);
    return { update: settingsUpdate, dispose: settingsDispose };
  }),
}));

const { createView } = await import('./view');
const { api } = await import('./api');

const account = { account_id: 1, address: 'a@b.at' } as AccountStatus;
const click = (app: HTMLElement, sel: string) => app.querySelector<HTMLButtonElement>(sel)!.click();

beforeEach(() => vi.clearAllMocks());

test('open and close settings switch the view and dispose each mount once', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  expect(app.querySelector('#home')).not.toBeNull();
  expect(app.querySelector('h1')!.textContent).toBe('OSULZER Mailbrain');

  click(app, '#open-settings');
  expect(homeDispose).toHaveBeenCalledTimes(1);
  expect(app.querySelector('#home')).toBeNull();
  expect(app.querySelector('#settings')).not.toBeNull();
  expect(app.querySelector('h1')!.textContent).toBe('OSULZER Mailbrain · Einstellungen');
  expect(app.querySelector('#close-settings')!.textContent).toBe('← Zurück');
  expect(app.querySelector('#open-settings')).toBeNull();

  click(app, '#close-settings');
  expect(settingsDispose).toHaveBeenCalledTimes(1);
  expect(app.querySelector('#home')).not.toBeNull();
  expect(app.querySelector('h1')!.textContent).toBe('OSULZER Mailbrain');
  expect(homeDispose).toHaveBeenCalledTimes(1);
});

test('show on the settings page updates it without switching the view', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  view.openSettings();
  const next = [account, { ...account, account_id: 2 }];
  view.show(next);
  expect(settingsUpdate).toHaveBeenCalledWith(next);
  expect(homeUpdate).not.toHaveBeenCalled();
  expect(app.querySelector('#settings')).not.toBeNull();
});

test('show on the start page updates it', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  view.show([account, account]);
  expect(homeUpdate).toHaveBeenCalledWith([account, account]);
});

test('removing the last account shows the connect form from either view and disposes the mount', () => {
  for (const settings of [false, true]) {
    vi.clearAllMocks();
    const app = document.createElement('div');
    const view = createView(app);
    view.show([account]);
    if (settings) view.openSettings();
    view.show([]);
    expect(app.textContent).toContain('Konto verbinden');
    expect(app.querySelector('header button')).toBeNull();
    expect(settings ? settingsDispose : homeDispose).toHaveBeenCalledTimes(1);
    // Adding an account again starts on the start page.
    view.show([account]);
    expect(app.querySelector('#home')).not.toBeNull();
  }
});

test('openHome from the start page does nothing', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  view.openHome();
  expect(homeDispose).not.toHaveBeenCalled();
});
