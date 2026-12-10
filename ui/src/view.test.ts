import { beforeEach, expect, test, vi } from 'vitest';
import type { AccountStatus, IndexOverview } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  return {
    ...real,
    api: {
      addAccount: vi.fn(),
      removeAccount: vi.fn(),
      updatePassword: vi.fn(),
      getStatus: vi.fn(),
      syncNow: vi.fn(), setEmbedThreads: vi.fn(),
      onStatus: vi.fn(),
      getIndexStatus: vi.fn(),
      onIndex: vi.fn(),
      listActivity: vi.fn(),
      onActivity: vi.fn(),
      getActivityUnseen: vi.fn(),
      markActivitySeen: vi.fn(),
      listMcpClients: vi.fn(),
      getAccountSettings: vi.fn(),
      getAttachmentSettings: vi.fn(),
      getInstructionsSettings: vi.fn(),
      getSpamToday: vi.fn(),
      onSpamMoved: vi.fn(),
    },
  };
});

const { api } = await import('./api');
const { createView } = await import('./view');

const account: AccountStatus = {
  account_id: 1, address: 'a@b.at', sync_state: 'idle', last_sync_at: null, last_error: null,
  total_messages: 3, headers_synced: 3, text_synced: 3, text_failed: 0, indexed: 3,
  attachments_total: 0, attachments_done: 0, attachments_failed: 0, attachments_skipped_size: 0,
};

const overview: IndexOverview = {
  index: { messages: 3, indexed: 2, pending_index: 0, failed_index: 0, pending_embed: 0, failed_embed: 0 },
  model_state: 'ready',
  mcp_url: 'http://127.0.0.1:47600/mcp',
  mcp_error: null,
  stdio_path: null,
  vectors_error: null,
  storage: { db_bytes: 1024 ** 2, vectors_bytes: 0, model_bytes: 0, attachment_cache_bytes: 0 },
  model_expected_bytes: 488_000_000,
  compute: { device: 'CPU', threads: 8, logical_cpus: 16 },
  usage: { memory_bytes: 400 * 1024 ** 2, cpu_percent: 12.4 },
};

let indexCb: (o: IndexOverview) => void;
const unlistenIndex = vi.fn();


/** Lets pending promise callbacks run. */
const settle = () => new Promise((r) => setTimeout(r, 0));

const button = (root: HTMLElement, text: string) =>
  [...root.querySelectorAll('button')].find((b) => b.textContent === text)!;

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview);
  vi.mocked(api.listActivity).mockResolvedValue([]);
  vi.mocked(api.listMcpClients).mockResolvedValue([]);
  vi.mocked(api.getStatus).mockResolvedValue([]);
  vi.mocked(api.onActivity).mockResolvedValue(() => {});
  vi.mocked(api.getSpamToday).mockResolvedValue([]);
  vi.mocked(api.onSpamMoved).mockResolvedValue(() => {});
  vi.mocked(api.getActivityUnseen).mockResolvedValue(0);
  vi.mocked(api.onIndex).mockImplementation(async (cb) => {
    indexCb = cb;
    return unlistenIndex;
  });
});

test('removing the account asks the backend again and shows the wizard', async () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  expect(app.querySelector('.wizard')).toBeNull();
  vi.mocked(api.removeAccount).mockResolvedValue(undefined);
  vi.mocked(api.getStatus).mockResolvedValue([]);
  button(app, 'Konto entfernen').click();
  button(app, 'Entfernen').click();
  await settle();
  expect(api.removeAccount).toHaveBeenCalledWith(1);
  expect(api.getStatus).toHaveBeenCalledTimes(1);
  expect(app.querySelector('.wizard')).not.toBeNull();
  expect(app.textContent).toContain('Willkommen bei Mailbrain');
});

test('a failed removal keeps the account and shows the error', async () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  vi.mocked(api.removeAccount).mockRejectedValue('Konto nicht gefunden.');
  button(app, 'Entfernen').click();
  await settle();
  expect(api.getStatus).not.toHaveBeenCalled();
  expect(app.querySelector('.wizard')).toBeNull();
  expect(app.textContent).toContain('Konto nicht gefunden.');
});

test('with an account the app shows the shell: sidebar, overview page, status and the server state', async () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  await settle();
  expect(app.querySelector('header.app-header h1')!.textContent).toBe('Übersicht');
  expect([...app.querySelectorAll('.nav-link')].map((b) => b.id)).toEqual([
    'nav-overview', 'nav-activity', 'nav-agents', 'nav-settings',
  ]);
  expect(app.querySelector('.shell-main section.home-status')).not.toBeNull();
  expect(app.querySelector('#shell-mcp')!.textContent).toBe('MCP-Server läuft · Port 47600');
  expect(api.getIndexStatus).toHaveBeenCalled();
  expect(api.getActivityUnseen).toHaveBeenCalled();
});

test('Activity and Agents are pages of their own and load their data when opened', async () => {
  const app = document.createElement('div');
  createView(app).show([account]);
  await settle();
  // The overview asks for the latest agent actions; the Activity page loads its own list when opened.
  vi.mocked(api.listActivity).mockClear();
  app.querySelector<HTMLButtonElement>('#nav-activity')!.click();
  await settle();
  expect(api.listActivity).toHaveBeenCalled();
  expect(app.querySelector('header.app-header h1')!.textContent).toBe('Aktivität');
  app.querySelector<HTMLButtonElement>('#nav-agents')!.click();
  await settle();
  expect(api.listMcpClients).toHaveBeenCalled();
  expect(app.textContent).toContain('MCP-Adresse: http://127.0.0.1:47600/mcp');
});

test('without an account the wizard is the whole page: no header buttons', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([]);
  expect(app.querySelector('.wizard')).not.toBeNull();
  expect(app.querySelector('.sidebar')).toBeNull();
  expect(app.querySelector('.nav-link')).toBeNull();
});

test('the overview follows index-changed and stops listening when another page opens', async () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  await settle();
  expect(app.textContent).toContain('2 von 3');
  indexCb({ ...overview, index: { ...overview.index, indexed: 3 } });
  expect(app.textContent).toContain('3 von 3');
  const before = unlistenIndex.mock.calls.length;
  prepareSettings();
  app.querySelector<HTMLButtonElement>('#nav-settings')!.click();
  expect(unlistenIndex.mock.calls.length).toBe(before + 2); // the status details and the bridge box
});

const second: AccountStatus = { ...account, account_id: 2, address: 'z@y.at' };

function prepareSettings() {
  vi.mocked(api.getAccountSettings).mockResolvedValue({
    display_name: null, smtp: null, signatures: [], allowed_recipients: [],
    folder_roles: [], folders: [], instructions: null, processed_keyword: false, agent_keyword: null, mail_language: null,
  });
  vi.mocked(api.getAttachmentSettings).mockResolvedValue({
    max_mb: 25, save_dir: null, default_save_dir: 'C:\\x', cache_bytes: 0, cache_limit_bytes: 1,
  });
  vi.mocked(api.getInstructionsSettings).mockResolvedValue({ general: null });
}

function openSettings(app: HTMLElement) {
  prepareSettings();
  app.querySelector<HTMLButtonElement>('#nav-settings')!.click();
}

const removeInSettings = (app: HTMLElement, address: string) => {
  [...app.querySelectorAll('button')].find((b) => b.getAttribute('aria-label') === `Konto ${address} entfernen`)!.click();
  button(app.querySelector<HTMLElement>('.confirm')!, 'Entfernen').click();
};

test('with accounts the wizard never appears; removing the last one in the settings brings it back', async () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account, second]);
  vi.mocked(api.getStatus).mockResolvedValue([account, second]);
  openSettings(app);
  await settle();
  view.show([account]);
  view.show([account, second]);
  expect(app.querySelector('#nav-settings')!.getAttribute('aria-current')).toBe('page');
  expect(app.textContent).not.toContain('Willkommen bei Mailbrain');

  vi.mocked(api.removeAccount).mockResolvedValue(undefined);
  vi.mocked(api.getStatus).mockResolvedValue([account]);
  removeInSettings(app, 'z@y.at');
  await settle();
  expect(api.removeAccount).toHaveBeenCalledWith(2);
  expect(app.querySelector('#nav-settings')!.getAttribute('aria-current')).toBe('page');
  expect(app.querySelector('.wizard')).toBeNull();

  vi.mocked(api.getStatus).mockResolvedValue([]);
  removeInSettings(app, 'a@b.at');
  await settle();
  expect(api.removeAccount).toHaveBeenCalledWith(1);
  expect(app.querySelector('.sidebar')).toBeNull();
  expect(app.textContent).toContain('Willkommen bei Mailbrain');
});

test('a status snapshot reaches the open settings page', async () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  vi.mocked(api.getStatus).mockResolvedValue([account]);
  openSettings(app);
  await settle();
  view.show([account, second]);
  expect([...app.querySelectorAll<HTMLOptionElement>('#set-account-select option')].map((o) => o.textContent))
    .toEqual(['a@b.at', 'z@y.at']);
});

test('a status-changed snapshot updates the start page in place', async () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([account]);
  await settle();
  view.show([{ ...account, address: 'neu@b.at' }]);
  expect(app.textContent).toContain('neu@b.at');
  expect(app.querySelector('#nav-settings')).not.toBeNull();
});

test('the wizard sits inside .wizard-page', () => {
  const app = document.createElement('div');
  createView(app).show([]);
  expect(app.querySelector('.wizard')!.closest('.wizard-page')).not.toBeNull();
});

test('the wizard replaces an error paragraph left in the container', () => {
  const app = document.createElement('div');
  const p = document.createElement('p');
  p.textContent = 'Der Status konnte nicht geladen werden.';
  app.append(p);
  createView(app).show([]);
  expect(app.querySelector('.wizard')).not.toBeNull();
  expect(app.textContent).not.toContain('Der Status konnte nicht geladen werden.');
});

test('a repeated show([]) keeps the wizard as it is', () => {
  const app = document.createElement('div');
  const view = createView(app);
  view.show([]);
  const wizard = app.querySelector('.wizard')!;
  view.show([]);
  expect(app.querySelector('.wizard')).toBe(wizard);
});
