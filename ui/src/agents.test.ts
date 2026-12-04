import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { AccountAccess, AccountStatus, IndexOverview, McpClient } from './api';
import { setLanguage } from './i18n';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  return {
    ...real,
    api: {
      ...real.api,
      getIndexStatus: vi.fn(),
      listMcpClients: vi.fn(),
      createMcpClient: vi.fn(),
      revokeMcpClient: vi.fn(),
      getStatus: vi.fn(),
      getClientAccess: vi.fn(),
      setAccess: vi.fn(),
    },
  };
});

const { api } = await import('./api');
const { mountAgents } = await import('./agents');

const settle = () => new Promise((r) => setTimeout(r, 0));

/** Text of the visible alerts. */
const alerts = (root: HTMLElement) =>
  [...root.querySelectorAll<HTMLElement>('.error[role="alert"]')].filter((e) => !e.hidden).map((e) => e.textContent).join(' | ');

const overview = (over: Partial<IndexOverview> = {}): IndexOverview => ({
  index: { messages: 0, indexed: 0, pending_index: 0, failed_index: 0, pending_embed: 0, failed_embed: 0 },
  model_state: 'ready',
  mcp_url: 'http://127.0.0.1:47600/mcp',
  mcp_error: null,
  stdio_path: null,
  vectors_error: null,
  storage: { db_bytes: 0, vectors_bytes: 0, model_bytes: 0, attachment_cache_bytes: 0 },
  model_expected_bytes: 488_000_000,
  compute: { device: 'CPU', threads: 8, logical_cpus: 16 },
  usage: { memory_bytes: 400 * 1024 ** 2, cpu_percent: 12.4 },
  ...over,
});

const client = (id: number, over: Partial<McpClient> = {}): McpClient => ({
  id, name: `Agent ${id}`, created_at: 1_700_000_000, last_used_at: null, revoked_at: null, ...over,
});

const TOKEN = 'mb_secret_token_123';

const mailbox = (id: number, address: string) => ({ account_id: id, address }) as AccountStatus;
const BOXES = [mailbox(1, 'office@musterfirma.example.com'), mailbox(2, 'anna@example.org')];
const grant = (id: number, address: string, level: 0 | 1 | 2 | 3): AccountAccess => ({ account_id: id, address, level });

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview());
  vi.mocked(api.listMcpClients).mockResolvedValue([]);
  vi.mocked(api.getStatus).mockResolvedValue([]);
  vi.mocked(api.getClientAccess).mockResolvedValue([]);
  vi.mocked(api.setAccess).mockResolvedValue(undefined);
});
afterEach(() => {
  setLanguage('de');
  Reflect.deleteProperty(navigator, 'clipboard');
});

async function open() {
  const root = document.createElement('div');
  const dispose = mountAgents(root);
  await settle();
  return { root, dispose };
}

const button = (root: HTMLElement, text: string) =>
  [...root.querySelectorAll('button')].find((b) => b.textContent === text)!;

async function create(root: HTMLElement, name = 'Claude Code') {
  vi.mocked(api.createMcpClient).mockResolvedValue({ client: client(1, { name }), token: TOKEN });
  root.querySelector<HTMLInputElement>('input')!.value = name;
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
}

test('shows the MCP address', async () => {
  const { root } = await open();
  expect(root.textContent).toContain('http://127.0.0.1:47600/mcp');
});

test('mcp_error replaces the address', async () => {
  vi.mocked(api.getIndexStatus).mockResolvedValue(
    overview({ mcp_url: null, mcp_error: { code: 'port_in_use', params: { port: 47600 } } }),
  );
  const { root } = await open();
  expect(alerts(root)).toContain('Port 47600 ist belegt.');
  expect(root.textContent).not.toContain('127.0.0.1:47600/mcp');
});

test('lists clients with state and hides revoke for revoked ones', async () => {
  vi.mocked(api.listMcpClients).mockResolvedValue([
    client(1, { name: '<b>evil</b>', last_used_at: 1_700_000_100 }),
    client(2, { revoked_at: 1_700_000_200 }),
  ]);
  const { root } = await open();
  const items = [...root.querySelectorAll('li.client')];
  expect(items.length).toBe(2);
  expect(root.querySelector('b')).toBeNull();
  expect(items[0]!.textContent).toContain('<b>evil</b>');
  expect(items[0]!.textContent).toContain('Aktiv');
  expect(items[0]!.textContent).toContain('Zuletzt genutzt');
  expect(items[1]!.textContent).toContain('Entzogen');
  expect(items[1]!.textContent).toContain('nie genutzt');
  expect(items[1]!.querySelector('button')).toBeNull();
});

test('creating an agent shows the token once with note and snippets containing it', async () => {
  const { root } = await open();
  await create(root);
  expect(api.createMcpClient).toHaveBeenCalledWith('Claude Code', []);
  expect(root.textContent).toContain('Dieser Schlüssel wird nur jetzt angezeigt.');
  expect(root.querySelector('.token')!.textContent).toBe(TOKEN);
  const snippets = [...root.querySelectorAll('pre')].map((p) => p.textContent);
  expect(snippets).toContain(
    `claude mcp add --transport http mailbrain http://127.0.0.1:47600/mcp --header "Authorization: Bearer ${TOKEN}"`,
  );
  const json = snippets.find((s) => s!.includes('mcpServers'))!;
  expect(JSON.parse(json!)).toEqual({
    mcpServers: {
      mailbrain: { command: 'mailbrain-mcp-stdio', env: { MAILBRAIN_TOKEN: TOKEN } },
    },
  });
  expect(api.listMcpClients).toHaveBeenCalledTimes(2);
  expect(root.querySelector('input')!.value).toBe('');
});

test('stdio config uses the installed path', async () => {
  const path = String.raw`C:\Program Files\Mailbrain\mailbrain-mcp-stdio.exe`;
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview({ stdio_path: path }));
  const { root } = await open();
  await create(root);
  const json = [...root.querySelectorAll('pre')].map((p) => p.textContent).find((s) => s!.includes('mcpServers'))!;
  expect(json).toContain(String.raw`C:\\Program Files`);
  expect(JSON.parse(json).mcpServers.mailbrain.command).toBe(path);
});

test('with the installed bridge the Claude Code command uses it instead of HTTP', async () => {
  const path = String.raw`C:\Program Files\Mailbrain\mailbrain-mcp-stdio.exe`;
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview({ stdio_path: path }));
  const { root } = await open();
  await create(root);
  const snippets = [...root.querySelectorAll('pre')].map((p) => p.textContent);
  expect(snippets).toContain(`claude mcp add mailbrain --env MAILBRAIN_TOKEN=${TOKEN} -- "${path}"`);
  expect(snippets.some((s) => s!.includes('--transport http'))).toBe(false);
});

test('the stdio bridge is recommended in both languages when it is installed', async () => {
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview({ stdio_path: '/opt/mailbrain/mailbrain-mcp-stdio' }));
  const { root } = await open();
  await create(root);
  expect(root.textContent).toContain('Empfohlen: Die stdio-Brücke übersteht Neustarts und startet Mailbrain bei Bedarf.');
  setLanguage('en');
  const second = await open();
  await create(second.root);
  expect(second.root.textContent).toContain(
    'Recommended: the stdio bridge survives restarts and starts Mailbrain when needed.',
  );
});

test('without the installed bridge (dev) there is no stdio recommendation', async () => {
  const { root } = await open();
  await create(root);
  expect(root.textContent).not.toContain('Empfohlen: Die stdio-Brücke');
  setLanguage('en');
  const second = await open();
  await create(second.root);
  expect(second.root.textContent).not.toContain('Recommended: the stdio bridge');
});

test('the token is never written to browser storage', async () => {
  const set = vi.spyOn(Storage.prototype, 'setItem');
  const { root } = await open();
  await create(root);
  expect(set).not.toHaveBeenCalled();
  set.mockRestore();
});

test('creating another agent removes the old token', async () => {
  const { root } = await open();
  await create(root);
  vi.mocked(api.createMcpClient).mockResolvedValue({ client: client(2), token: 'mb_second' });
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(root.textContent).not.toContain(TOKEN);
  expect(root.querySelector('.token')!.textContent).toBe('mb_second');
});

test('leaving the page removes the token from the DOM', async () => {
  const { root, dispose } = await open();
  await create(root);
  expect(root.textContent).toContain(TOKEN);
  dispose();
  expect(root.textContent).not.toContain(TOKEN);
});

test('a create that finishes after leaving the tab does not render the token', async () => {
  const { root, dispose } = await open();
  let resolve!: (v: { client: McpClient; token: string }) => void;
  vi.mocked(api.createMcpClient).mockReturnValue(new Promise((r) => (resolve = r)));
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  dispose();
  resolve({ client: client(1), token: TOKEN });
  await settle();
  expect(root.textContent).not.toContain(TOKEN);
});

test('an empty name shows the backend error', async () => {
  const { root } = await open();
  vi.mocked(api.createMcpClient).mockRejectedValue('Bitte einen Namen eingeben.');
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.createMcpClient).toHaveBeenCalledWith('', []);
  expect(alerts(root)).toBe('Bitte einen Namen eingeben.');
  expect(root.querySelector('.token')).toBeNull();
});

test('revoking asks inline first, then calls the command and reloads', async () => {
  vi.mocked(api.listMcpClients).mockResolvedValue([client(7)]);
  const { root } = await open();
  button(root, 'Zugriff entziehen').click();
  expect(api.revokeMcpClient).not.toHaveBeenCalled();
  expect(root.querySelector('li.client')!.textContent).toContain('wirklich');
  button(root, 'Abbrechen').click();
  expect(button(root, 'Zugriff entziehen')).toBeDefined();
  button(root, 'Zugriff entziehen').click();
  vi.mocked(api.revokeMcpClient).mockResolvedValue(undefined);
  vi.mocked(api.listMcpClients).mockResolvedValue([client(7, { revoked_at: 1_700_000_300 })]);
  button(root, 'Entziehen').click();
  await settle();
  expect(api.revokeMcpClient).toHaveBeenCalledWith(7);
  expect(root.querySelector('li.client')!.textContent).toContain('Entzogen');
});

test('a failed revoke shows the error', async () => {
  vi.mocked(api.listMcpClients).mockResolvedValue([client(7)]);
  const { root } = await open();
  button(root, 'Zugriff entziehen').click();
  vi.mocked(api.revokeMcpClient).mockRejectedValue('Agent nicht gefunden.');
  button(root, 'Entziehen').click();
  await settle();
  expect(alerts(root)).toBe('Agent nicht gefunden.');
});

test('Kopieren writes the token to the clipboard and confirms', async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
  const { root } = await open();
  await create(root);
  button(root, 'Kopieren').click();
  await settle();
  expect(writeText).toHaveBeenCalledWith(TOKEN);
  expect(root.textContent).toContain('Kopiert.');
});

test('Kopieren reports failure when the clipboard rejects or is missing', async () => {
  const { root } = await open();
  await create(root);
  button(root, 'Kopieren').click();
  await settle();
  expect(root.textContent).toContain('Kopieren nicht möglich.');
  Object.defineProperty(navigator, 'clipboard', {
    value: { writeText: vi.fn().mockRejectedValue(new Error('denied')) },
    configurable: true,
  });
  button(root, 'Kopieren').click();
  await settle();
  expect(root.textContent).toContain('Kopieren nicht möglich.');
});

test('agent texts are English after switching the language', async () => {
  setLanguage('en');
  vi.mocked(api.listMcpClients).mockResolvedValue([client(1, { revoked_at: 1_700_000_100 }), client(2)]);
  const { root } = await open();
  expect(root.textContent).toContain('MCP address: http://127.0.0.1:47600/mcp');
  expect(button(root, 'Revoke access')).toBeTruthy();
  expect(root.textContent).toContain('never used');
});

test('the HTTP command uses the reported MCP address (a dev build listens on its own port)', async () => {
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview({ mcp_url: 'http://127.0.0.1:47601/mcp' }));
  const { root } = await open();
  await create(root);
  const snippets = [...root.querySelectorAll('pre')].map((p) => p.textContent);
  expect(snippets).toContain(
    `claude mcp add --transport http mailbrain http://127.0.0.1:47601/mcp --header "Authorization: Bearer ${TOKEN}"`,
  );
  expect(root.textContent).not.toContain('47600');
});

test('the bridge path is shown permanently with a copy button, not only after creating a key', async () => {
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview({ stdio_path: 'C:\\App\\mailbrain-mcp-stdio.exe' }));
  const { root } = await open();
  expect(root.querySelector('.bridge-path')!.textContent).toBe('C:\\App\\mailbrain-mcp-stdio.exe');
  expect(button(root, 'Pfad kopieren')).toBeDefined();
  expect(root.querySelector('.token-panel')).toBeNull();
});

test('without a bridge the agents page shows the HTTP command with the reported address', async () => {
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview({ mcp_url: 'http://127.0.0.1:47601/mcp' }));
  const { root } = await open();
  expect(root.querySelector('.bridge-path')!.textContent).toContain('mailbrain http://127.0.0.1:47601/mcp');
});

test('a dev server on another port is passed to the stdio bridge in the command and the JSON', async () => {
  const { claudeCodeCommand, stdioConfig } = await import('./agents');
  const path = 'C:\dev\mailbrain-mcp-stdio.exe';
  const dev = 'http://127.0.0.1:47601/mcp';
  expect(claudeCodeCommand(dev, TOKEN, path)).toBe(
    `claude mcp add mailbrain --env MAILBRAIN_TOKEN=${TOKEN} --env MAILBRAIN_URL=${dev} -- "${path}"`,
  );
  expect(JSON.parse(stdioConfig(TOKEN, path, dev)).mcpServers.mailbrain.env).toEqual({
    MAILBRAIN_TOKEN: TOKEN,
    MAILBRAIN_URL: dev,
  });
  // The release port is the bridge's default: no variable.
  const release = 'http://127.0.0.1:47600/mcp';
  expect(claudeCodeCommand(release, TOKEN, path)).not.toContain('MAILBRAIN_URL');
  expect(JSON.parse(stdioConfig(TOKEN, path, release)).mcpServers.mailbrain.env).toEqual({ MAILBRAIN_TOKEN: TOKEN });
  expect(claudeCodeCommand(null, TOKEN, path)).not.toContain('MAILBRAIN_URL');
});

const confirmBox = (root: HTMLElement) => root.querySelector<HTMLElement>('.confirm[role="group"]');
const confirmButton = (root: HTMLElement, text: string) =>
  [...confirmBox(root)!.querySelectorAll('button')].find((b) => b.textContent === text)!;
const formSelects = (root: HTMLElement) => [...root.querySelectorAll<HTMLSelectElement>('form.add-agent select')];
const pick = (select: HTMLSelectElement, level: string) => {
  select.value = level;
  select.dispatchEvent(new Event('change', { bubbles: true }));
};

test('add_form_lists_mailboxes_at_no_access', async () => {
  vi.mocked(api.getStatus).mockResolvedValue(BOXES);
  const { root } = await open();
  const rows = [...root.querySelectorAll('form.add-agent .access-row')];
  expect(rows.map((r) => r.querySelector('.access-name')!.textContent)).toEqual([
    'office@musterfirma.example.com', 'anna@example.org',
  ]);
  expect(formSelects(root).map((s) => s.value)).toEqual(['0', '0']);
  expect(formSelects(root).map((s) => s.getAttribute('aria-label'))).toEqual([
    'office@musterfirma.example.com', 'anna@example.org',
  ]);
});

test('add_sends_only_granted_rows', async () => {
  vi.mocked(api.getStatus).mockResolvedValue(BOXES);
  const { root } = await open();
  pick(formSelects(root)[1]!, '2');
  await create(root);
  expect(api.createMcpClient).toHaveBeenCalledWith('Claude Code', [{ accountId: 2, level: 2 }]);
  expect(root.textContent).not.toContain('sieht noch kein Postfach');
  expect(root.querySelector('.token')!.textContent).toBe(TOKEN);
});

test('all_zero_shows_the_no_mailbox_note', async () => {
  vi.mocked(api.getStatus).mockResolvedValue(BOXES);
  const { root } = await open();
  await create(root);
  expect(api.createMcpClient).toHaveBeenCalledWith('Claude Code', []);
  expect(root.textContent).toContain('sieht noch kein Postfach');
  expect(root.querySelector('.token')!.textContent).toBe(TOKEN);
});

test('without any mailbox the form has no rows and the agent is still created with the note', async () => {
  const { root } = await open();
  expect(formSelects(root)).toEqual([]);
  await create(root);
  expect(api.createMcpClient).toHaveBeenCalledWith('Claude Code', []);
  expect(root.textContent).toContain('sieht noch kein Postfach');
});

test('agent_row_edits_its_grants', async () => {
  vi.mocked(api.listMcpClients).mockResolvedValue([client(7, { name: 'Cursor' }), client(8, { revoked_at: 1_700_000_200 })]);
  vi.mocked(api.getClientAccess).mockResolvedValue([
    grant(1, 'office@musterfirma.example.com', 1), grant(2, 'anna@example.org', 0),
  ]);
  const { root } = await open();
  expect(api.getClientAccess).toHaveBeenCalledTimes(1);
  expect(api.getClientAccess).toHaveBeenCalledWith(7);
  const selects = [...root.querySelectorAll<HTMLSelectElement>('li.client select')];
  expect(selects.map((s) => s.value)).toEqual(['1', '0']);
  expect(selects[1]!.getAttribute('aria-label')).toBe('anna@example.org');
  pick(selects[1]!, '2');
  await settle();
  expect(api.setAccess).toHaveBeenCalledWith(7, 2, 2);
  expect(selects[1]!.value).toBe('2');
  expect(selects[1]!.disabled).toBe(false);
  expect(confirmBox(root)).toBeNull();
});

test('raising_an_agent_row_to_full_asks_first', async () => {
  vi.mocked(api.listMcpClients).mockResolvedValue([client(7, { name: 'Cursor' })]);
  vi.mocked(api.getClientAccess).mockResolvedValue([grant(2, 'anna@example.org', 1)]);
  const { root } = await open();
  const select = root.querySelector<HTMLSelectElement>('li.client select')!;
  pick(select, '3');
  await settle();
  expect(api.setAccess).not.toHaveBeenCalled();
  expect(select.value).toBe('1');
  confirmButton(root, 'Abbrechen').click();
  await settle();
  expect(confirmBox(root)).toBeNull();
  expect(select.value).toBe('1');
  expect(api.setAccess).not.toHaveBeenCalled();

  pick(select, '3');
  confirmButton(root, 'Erhöhen').click();
  await settle();
  expect(api.setAccess).toHaveBeenCalledWith(7, 2, 3);
  expect(select.value).toBe('3');
  expect(confirmBox(root)).toBeNull();
});

test('a failed raise to full puts the old level back', async () => {
  vi.mocked(api.listMcpClients).mockResolvedValue([client(7)]);
  vi.mocked(api.getClientAccess).mockResolvedValue([grant(1, 'office@musterfirma.example.com', 2)]);
  vi.mocked(api.setAccess).mockRejectedValue(new Error('boom'));
  const { root } = await open();
  const select = root.querySelector<HTMLSelectElement>('li.client select')!;
  pick(select, '3');
  confirmButton(root, 'Erhöhen').click();
  await settle();
  expect(select.value).toBe('2');
  expect(select.disabled).toBe(false);
  // after the failure a lower level still saves at once
  vi.mocked(api.setAccess).mockResolvedValue(undefined);
  pick(select, '1');
  await settle();
  expect(api.setAccess).toHaveBeenLastCalledWith(7, 1, 1);
  expect(select.value).toBe('1');
});

test('the add form asks before full access and keeps the row until confirmed', async () => {
  vi.mocked(api.getStatus).mockResolvedValue(BOXES);
  const { root } = await open();
  const [, anna] = formSelects(root);
  pick(anna!, '3');
  expect(anna!.value).toBe('0');
  expect(confirmBox(root)).not.toBeNull();
  confirmButton(root, 'Abbrechen').click();
  expect(anna!.value).toBe('0');
  pick(anna!, '3');
  confirmButton(root, 'Erhöhen').click();
  expect(anna!.value).toBe('3');
  await create(root);
  expect(api.createMcpClient).toHaveBeenCalledWith('Claude Code', [{ accountId: 2, level: 3 }]);
});

test('creating while the full access question is open grants nothing unconfirmed', async () => {
  vi.mocked(api.getStatus).mockResolvedValue(BOXES);
  const { root } = await open();
  pick(formSelects(root)[1]!, '3');
  await create(root);
  expect(api.createMcpClient).toHaveBeenCalledWith('Claude Code', []);
});

test('a failed grant change puts the old level back and shows the error', async () => {
  vi.mocked(api.listMcpClients).mockResolvedValue([client(7)]);
  vi.mocked(api.getClientAccess).mockResolvedValue([grant(1, 'office@musterfirma.example.com', 2)]);
  vi.mocked(api.setAccess).mockRejectedValue(new Error('boom'));
  const { root } = await open();
  const select = root.querySelector<HTMLSelectElement>('li.client select')!;
  pick(select, '0');
  await settle();
  expect(select.value).toBe('2');
  expect(select.disabled).toBe(false);
  expect(alerts(root)).toContain('Unerwarteter Fehler');
});

test('one failing grants call still renders every agent, with an error line instead of its selects', async () => {
  vi.mocked(api.listMcpClients).mockResolvedValue([client(7, { name: 'Cursor' }), client(8, { name: 'Zed' })]);
  vi.mocked(api.getClientAccess).mockImplementation(async (id) => {
    if (id === 7) throw new Error('boom');
    return [grant(1, 'office@musterfirma.example.com', 1)];
  });
  const { root } = await open();
  const items = [...root.querySelectorAll('li.client')];
  expect(items.length).toBe(2);
  expect(items.map((i) => i.querySelector('button.danger') !== null)).toEqual([true, true]);
  expect(items[0]!.querySelectorAll('select').length).toBe(0);
  expect(items[0]!.textContent).toContain('konnte nicht geladen werden');
  expect(items[1]!.querySelectorAll('select').length).toBe(1);
  expect(items[1]!.textContent).not.toContain('konnte nicht geladen werden');
});
