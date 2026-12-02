import { beforeEach, expect, test, vi } from 'vitest';
import type { AccountStatus } from './api';

const wizardDispose = vi.fn();
let wizardDone: () => void = () => {};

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
    root.append(Object.assign(document.createElement('p'), { id: 'home' }));
    return { update: vi.fn(), dispose: vi.fn() };
  }),
}));
vi.mock('./wizard', () => ({
  mountWizard: vi.fn((root: HTMLElement, done: () => void) => {
    root.append(Object.assign(document.createElement('p'), { id: 'wizard' }));
    wizardDone = done;
    return wizardDispose;
  }),
}));

const { createView } = await import('./view');
const { api } = await import('./api');
const { mountWizard } = await import('./wizard');

const account = { account_id: 1, address: 'anna@example.com' } as AccountStatus;
const settle = () => new Promise((r) => setTimeout(r, 0));

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api.getIndexStatus).mockResolvedValue({ mcp_url: null, mcp_error: null } as never);
  vi.mocked(api.onIndex).mockResolvedValue(() => {});
  vi.mocked(api.onActivity).mockResolvedValue(() => {});
  vi.mocked(api.getActivityUnseen).mockResolvedValue(0);
});

test('without an account the wizard is shown, once', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([]);
  view.show([]);
  expect(mountWizard).toHaveBeenCalledTimes(1);
  expect(app.querySelector('#wizard')).not.toBeNull();
  expect(app.querySelector('.sidebar')).toBeNull();
});

test('with an account from the start the wizard is never shown', () => {
  const app = document.createElement('div');
  createView(app).show([account]);
  expect(mountWizard).not.toHaveBeenCalled();
  expect(app.querySelector('.sidebar')).not.toBeNull();
});

test('the account the wizard adds does not end it; finishing shows the overview', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([]);
  view.show([account]);
  expect(app.querySelector('#wizard')).not.toBeNull();
  expect(app.querySelector('.sidebar')).toBeNull();
  wizardDone();
  expect(wizardDispose).toHaveBeenCalledTimes(1);
  expect(app.querySelector('#wizard')).toBeNull();
  expect(app.querySelector('#home')).not.toBeNull();
  expect(app.querySelector('.sidebar')).not.toBeNull();
});

test('finishing before the status arrived asks the backend', async () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([]);
  vi.mocked(api.getStatus).mockResolvedValue([account]);
  wizardDone();
  await settle();
  expect(api.getStatus).toHaveBeenCalledTimes(1);
  expect(app.querySelector('#home')).not.toBeNull();
  expect(mountWizard).toHaveBeenCalledTimes(1);
});
