import { beforeEach, expect, test, vi } from 'vitest';
import type { AccountStatus } from './api';
import { setLanguage } from './i18n';

const homeDispose = vi.fn();
const homeUpdate = vi.fn();
const settingsDispose = vi.fn();
const settingsUpdate = vi.fn();
const activityDispose = vi.fn();
const agentsDispose = vi.fn();
let settingsPageNow = 'accounts';
let newest: (id: number) => void = () => {};
let indexCb: (o: { mcp_url: string | null; mcp_error: null }) => void = () => {};
let activityCb: () => void = () => {};

vi.mock('./api', () => ({
  api: {
    getStatus: vi.fn(),
    getIndexStatus: vi.fn(),
    onIndex: vi.fn(),
    onActivity: vi.fn(),
    getActivityUnseen: vi.fn(),
    markActivitySeen: vi.fn(),
  },
}));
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
    return { update: settingsUpdate, dispose: settingsDispose, currentPage: () => settingsPageNow };
  }),
}));
vi.mock('./activity', () => ({
  mountActivity: vi.fn((root: HTMLElement, onNewest: (id: number) => void) => {
    root.append(Object.assign(document.createElement('p'), { id: 'activity' }));
    newest = onNewest;
    return activityDispose;
  }),
}));
vi.mock('./agents', () => ({
  mountAgents: vi.fn((root: HTMLElement) => {
    root.append(Object.assign(document.createElement('p'), { id: 'agents' }));
    return agentsDispose;
  }),
}));

const { createView } = await import('./view');
const { api } = await import('./api');
const { mountSettings } = await import('./settings');

const account = { account_id: 1, address: 'a@b.at' } as AccountStatus;
const click = (app: HTMLElement, sel: string) => app.querySelector<HTMLButtonElement>(sel)!.click();
const settle = () => new Promise((r) => setTimeout(r, 0));
const badge = (app: HTMLElement) => app.querySelector<HTMLElement>('#nav-activity-badge')!;

beforeEach(() => {
  vi.clearAllMocks();
  setLanguage('de');
  settingsPageNow = 'accounts';
  vi.mocked(api.getIndexStatus).mockResolvedValue({ mcp_url: 'http://127.0.0.1:47600/mcp', mcp_error: null } as never);
  vi.mocked(api.onIndex).mockImplementation(async (cb) => {
    indexCb = cb as never;
    return () => {};
  });
  vi.mocked(api.onActivity).mockImplementation(async (cb) => {
    activityCb = cb;
    return () => {};
  });
  vi.mocked(api.getActivityUnseen).mockResolvedValue(0);
  vi.mocked(api.markActivitySeen).mockResolvedValue(undefined);
});

test('the sidebar switches pages and disposes each mount once', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  expect(app.querySelector('#home')).not.toBeNull();
  expect(app.querySelector('h1')!.textContent).toBe('Übersicht');

  click(app, '#nav-settings');
  expect(homeDispose).toHaveBeenCalledTimes(1);
  expect(app.querySelector('#home')).toBeNull();
  expect(app.querySelector('#settings')).not.toBeNull();
  expect(app.querySelector('h1')!.textContent).toBe('Einstellungen');
  expect(app.querySelector('#nav-settings')!.getAttribute('aria-current')).toBe('page');

  click(app, '#nav-agents');
  expect(settingsDispose).toHaveBeenCalledTimes(1);
  expect(app.querySelector('#agents')).not.toBeNull();
  click(app, '#nav-activity');
  expect(agentsDispose).toHaveBeenCalledTimes(1);
  expect(app.querySelector('#activity')).not.toBeNull();
  click(app, '#nav-overview');
  expect(activityDispose).toHaveBeenCalledTimes(1);
  expect(app.querySelector('#home')).not.toBeNull();
  // Clicking the open entry does not remount.
  click(app, '#nav-overview');
  expect(homeDispose).toHaveBeenCalledTimes(1);
});

test('reopening Settings continues on the sub-page that was open', () => {
  const app = document.createElement('div');
  createView(app).show([account]);
  click(app, '#nav-settings');
  expect(mountSettings).toHaveBeenLastCalledWith(expect.any(HTMLElement), expect.any(Function), undefined);
  settingsPageNow = 'llm';
  click(app, '#nav-agents');
  click(app, '#nav-settings');
  expect(mountSettings).toHaveBeenLastCalledWith(expect.any(HTMLElement), expect.any(Function), 'llm');
});

test('a language switch keeps the page and the sub-page of the settings', () => {
  const app = document.createElement('div');
  createView(app).show([account]);
  click(app, '#nav-settings');
  settingsPageNow = 'language';
  setLanguage('en');
  expect(app.querySelector('h1')!.textContent).toBe('Settings');
  expect(app.querySelector('#nav-settings')!.getAttribute('aria-current')).toBe('page');
  expect(app.querySelector('#nav-overview')!.textContent).toBe('Overview');
  expect(mountSettings).toHaveBeenLastCalledWith(expect.any(HTMLElement), expect.any(Function), 'language');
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

test('show on the overview updates it', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  view.show([account, account]);
  expect(homeUpdate).toHaveBeenCalledWith([account, account]);
});

test('removing the last account shows the wizard without a sidebar and disposes the mount', () => {
  for (const settings of [false, true]) {
    vi.clearAllMocks();
    const app = document.createElement('div');
    const view = createView(app);
    view.show([account]);
    if (settings) view.openSettings();
    view.show([]);
    expect(app.textContent).toContain('Willkommen bei Mailbrain');
    expect(app.querySelector('.sidebar')).toBeNull();
    expect(settings ? settingsDispose : homeDispose).toHaveBeenCalledTimes(1);
    // The account the wizard adds does not end it: the shell comes when the wizard is done.
    view.show([account]);
    expect(app.querySelector('.wizard')).not.toBeNull();
    expect(app.querySelector('.sidebar')).toBeNull();
  }
});

test('openHome from the overview does nothing', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  view.openHome();
  expect(homeDispose).not.toHaveBeenCalled();
});

test('the badge shows the unseen count, is cleared by opening Activity and marks the newest as seen', async () => {
  vi.mocked(api.getActivityUnseen).mockResolvedValue(3);
  const app = document.createElement('div');
  createView(app).show([account]);
  expect(badge(app).hidden).toBe(true);
  await settle();
  expect(badge(app).hidden).toBe(false);
  expect(badge(app).textContent).toBe('3');

  click(app, '#nav-activity');
  expect(badge(app).hidden).toBe(true);
  newest(42);
  expect(api.markActivitySeen).toHaveBeenCalledWith(42);

  // While Activity is open a new event does not bring the badge back.
  vi.mocked(api.getActivityUnseen).mockResolvedValue(1);
  activityCb();
  await settle();
  expect(badge(app).hidden).toBe(true);

  // On another page the next event asks again.
  click(app, '#nav-agents');
  activityCb();
  await settle();
  expect(badge(app).textContent).toBe('1');
});

test('an unreadable count leaves the badge hidden', async () => {
  vi.mocked(api.getActivityUnseen).mockRejectedValue('x');
  const app = document.createElement('div');
  createView(app).show([account]);
  await settle();
  expect(badge(app).hidden).toBe(true);
});

test('the footer takes the port from the index status and follows index events', async () => {
  const app = document.createElement('div');
  createView(app).show([account]);
  await settle();
  expect(app.querySelector('#shell-mcp')!.textContent).toBe('MCP-Server läuft · Port 47600');
  indexCb({ mcp_url: 'http://127.0.0.1:47601/mcp', mcp_error: null });
  expect(app.querySelector('#shell-mcp')!.textContent).toBe('MCP-Server läuft · Port 47601');
});
