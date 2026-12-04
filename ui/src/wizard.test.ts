import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { AccountStatus, IndexOverview } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  return {
    ...real,
    api: {
      ...real.api,
      checkAccount: vi.fn(),
      addAccount: vi.fn(),
      createMcpClient: vi.fn(),
      getIndexStatus: vi.fn(),
      onIndex: vi.fn(),
      getStatus: vi.fn(),
      onStatus: vi.fn(),
      setUiLanguage: vi.fn(),
    },
  };
});

const { api } = await import('./api');
const { mountWizard, openAddAccountDialog } = await import('./wizard');
const { setLanguage } = await import('./i18n');

const account: AccountStatus = {
  account_id: 1, address: 'anna@example.com', sync_state: 'syncing', last_sync_at: null, last_error: null,
  total_messages: 400, headers_synced: 400, text_synced: 100, text_failed: 0, indexed: 100,
  attachments_total: 0, attachments_done: 0, attachments_failed: 0, attachments_skipped_size: 0,
};

const overview: IndexOverview = {
  index: { messages: 400, indexed: 100, pending_index: 300, failed_index: 0, pending_embed: 0, failed_embed: 0 },
  model_state: 'missing',
  mcp_url: 'http://127.0.0.1:47600/mcp',
  mcp_error: null,
  stdio_path: 'C:\\Programme\\Mailbrain\\mailbrain-mcp-stdio.exe',
  vectors_error: null,
  storage: { db_bytes: 0, vectors_bytes: 0, model_bytes: 100 * 1024 ** 2, attachment_cache_bytes: 0 },
  model_expected_bytes: 465 * 1024 ** 2,
  compute: { device: 'CPU', threads: 4, logical_cpus: 8 },
  usage: { memory_bytes: 0, cpu_percent: 0 },
};

const settle = () => new Promise((r) => setTimeout(r, 0));
const PASSWORD = 'abcd efgh ijkl mnop';
const clipboard = { writeText: vi.fn() };
let root: HTMLElement;
let dispose: () => void;
let done: ReturnType<typeof vi.fn<() => void>>;

beforeEach(() => {
  vi.resetAllMocks();
  setLanguage('de');
  Object.defineProperty(navigator, 'clipboard', { value: clipboard, configurable: true });
  clipboard.writeText.mockResolvedValue(undefined);
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview);
  vi.mocked(api.onIndex).mockResolvedValue(() => {});
  vi.mocked(api.getStatus).mockResolvedValue([account]);
  vi.mocked(api.onStatus).mockResolvedValue(() => {});
  vi.mocked(api.checkAccount).mockResolvedValue({ folders: 14, inbox_messages: 7700, smtp: 'ok' });
  vi.mocked(api.addAccount).mockResolvedValue(account);
  root = document.createElement('div');
  document.body.append(root);
  done = vi.fn();
});

afterEach(() => {
  dispose?.();
  root.remove();
  document.body.replaceChildren();
  setLanguage('de');
});

const mount = () => {
  dispose = mountWizard(root, done);
};
const buttons = (scope: ParentNode = root) => [...scope.querySelectorAll('button')];
const btn = (text: string, scope: ParentNode = root) => buttons(scope).find((b) => b.textContent === text)!;
const heading = () => root.querySelector('h2')!.textContent;
const current = () => root.querySelector('.wizard-steps [aria-current="step"]')!.textContent;
const input = (id: string, scope: ParentNode = root) => scope.querySelector<HTMLInputElement>(`#${id}`)!;
function type(id: string, value: string, scope: ParentNode = root): void {
  const i = input(id, scope);
  i.value = value;
  i.dispatchEvent(new Event('input', { bubbles: true }));
}
const pick = (provider: 'gmail' | 'imap', scope: ParentNode = root) =>
  scope.querySelector<HTMLElement>(`[data-provider="${provider}"]`)!.click();

async function toSignIn(provider: 'gmail' | 'imap' = 'gmail'): Promise<void> {
  mount();
  btn('Weiter').click();
  pick(provider);
  btn('Weiter').click();
}

async function fillAndTest(): Promise<void> {
  type('wizard-address', 'anna@example.com');
  type('wizard-password', PASSWORD);
  btn('Verbindung testen').click();
  await settle();
}

test('the steps come in order and Later on the last one finishes', async () => {
  mount();
  expect(heading()).toBe('Willkommen bei Mailbrain');
  expect(current()).toContain('Willkommen');
  btn('Weiter').click();
  expect(current()).toContain('Anbieter');
  pick('gmail');
  btn('Weiter').click();
  expect(current()).toContain('Anmelden');
  await fillAndTest();
  btn('Weiter').click();
  await settle();
  expect(current()).toContain('Indizieren');
  btn('Weiter').click();
  expect(current()).toContain('Agent');
  expect(done).not.toHaveBeenCalled();
  btn('Später').click();
  expect(done).toHaveBeenCalledTimes(1);
});

test('Outlook is not offered', () => {
  mount();
  btn('Weiter').click();
  expect(root.textContent).not.toMatch(/Outlook|Microsoft/);
  expect([...root.querySelectorAll('[data-provider]')].map((e) => (e as HTMLElement).dataset.provider)).toEqual(['gmail', 'imap']);
});

test('the language switch on the first step redraws the wizard in that language', async () => {
  vi.mocked(api.setUiLanguage).mockResolvedValue({ setting: 'en', effective: 'en', system: 'de' });
  mount();
  [...root.querySelectorAll<HTMLElement>('[data-lang]')].find((b) => b.dataset.lang === 'en')!.click();
  await settle();
  expect(api.setUiLanguage).toHaveBeenCalledWith('en');
  expect(heading()).toBe('Welcome to Mailbrain');
  expect(btn('Next')).toBeDefined();
});

test('Next on the sign-in step stays disabled until a test succeeded, and an edit disables it again', async () => {
  await toSignIn();
  expect(btn('Weiter').disabled).toBe(true);
  type('wizard-address', 'anna@example.com');
  type('wizard-password', PASSWORD);
  expect(btn('Weiter').disabled).toBe(true);
  btn('Verbindung testen').click();
  await settle();
  expect(btn('Weiter').disabled).toBe(false);
  expect(root.textContent).toContain('Verbunden: 7.700 Mails in 14 Ordnern');
  expect(root.textContent).toContain('Senden funktioniert');
  type('wizard-password', `${PASSWORD}x`);
  expect(btn('Weiter').disabled).toBe(true);
});

test('Gmail with the Gmail preset sends imap.gmail.com and its SMTP settings', async () => {
  await toSignIn();
  await fillAndTest();
  expect(api.checkAccount).toHaveBeenCalledWith({
    address: 'anna@example.com', imap_host: 'imap.gmail.com', imap_port: 993,
    username: 'anna@example.com', password: PASSWORD,
    smtp_host: 'smtp.gmail.com', smtp_port: 465, smtp_security: 'tls',
  });
});

test('Gmail rejecting the password explains the app password and offers the help link', async () => {
  vi.mocked(api.checkAccount).mockRejectedValue({ code: 'auth' });
  await toSignIn();
  await fillAndTest();
  expect(root.querySelector('.wizard-alert.err')!.textContent).toContain('App-Passwort');
  expect(root.textContent).toContain('https://support.google.com/accounts/answer/185833');
  expect(btn('Weiter').disabled).toBe(true);
});

test('the help link copies the address instead of navigating the app', async () => {
  await toSignIn();
  const link = root.querySelector<HTMLElement>('.wizard-help-link')!;
  const click = new MouseEvent('click', { bubbles: true, cancelable: true });
  link.dispatchEvent(click);
  await settle();
  expect(click.defaultPrevented).toBe(true);
  expect(clipboard.writeText).toHaveBeenCalledWith('https://support.google.com/accounts/answer/185833');
});

test('another provider failing to sign in gets the plain message without the Gmail hint', async () => {
  vi.mocked(api.checkAccount).mockRejectedValue({ code: 'auth' });
  await toSignIn('imap');
  type('wizard-imap-host', 'imap.example.org');
  await fillAndTest();
  const err = root.querySelector('.wizard-alert.err')!;
  expect(err.textContent).toContain('Anmeldung fehlgeschlagen');
  expect(root.textContent).not.toContain('support.google.com');
});

test('Gmail failing for another reason shows that error, not the app-password text', async () => {
  vi.mocked(api.checkAccount).mockRejectedValue({ code: 'server_unreachable', params: { detail: 'timeout' } });
  await toSignIn();
  await fillAndTest();
  expect(root.querySelector('.wizard-alert.err')!.textContent).toContain('Server nicht erreichbar: timeout');
  expect(root.textContent).not.toContain('support.google.com');
});

test('a Gmail server entered by hand also gets the hint', async () => {
  vi.mocked(api.checkAccount).mockRejectedValue({ code: 'auth' });
  await toSignIn('imap');
  type('wizard-imap-host', 'imap.gmail.com');
  await fillAndTest();
  expect(root.textContent).toContain('support.google.com');
});

test('a failed SMTP check is only a warning: Next stays possible', async () => {
  vi.mocked(api.checkAccount).mockResolvedValue({ folders: 3, inbox_messages: 1, smtp: 'failed' });
  await toSignIn();
  await fillAndTest();
  expect(root.querySelector('.wizard-alert.ok')!.textContent).toContain('Verbunden: 1 Mail in 3 Ordnern');
  expect(root.querySelector('.wizard-alert.warn')).not.toBeNull();
  expect(btn('Weiter').disabled).toBe(false);
});

test('Enter server manually shows the IMAP and SMTP fields with the preset', async () => {
  await toSignIn();
  expect(root.querySelector<HTMLElement>('.wizard-manual')!.hidden).toBe(true);
  btn('Server selbst eintragen').click();
  expect(root.querySelector<HTMLElement>('.wizard-manual')!.hidden).toBe(false);
  expect(input('wizard-imap-host').value).toBe('imap.gmail.com');
  expect(input('wizard-imap-port').value).toBe('993');
  expect(input('wizard-smtp-host').value).toBe('smtp.gmail.com');
  type('wizard-imap-host', 'imap.example.net');
  expect(input('wizard-smtp-host').value).toBe('smtp.gmail.com');
});

test('for Other the server fields are open and the SMTP host follows the IMAP host', async () => {
  await toSignIn('imap');
  expect(root.querySelector<HTMLElement>('.wizard-manual')!.hidden).toBe(false);
  type('wizard-imap-host', 'imap.firma.example.org');
  expect(input('wizard-smtp-host').value).toBe('smtp.firma.example.org');
});

test('a wrong port is reported without calling the backend', async () => {
  await toSignIn('imap');
  type('wizard-address', 'anna@example.com');
  type('wizard-imap-host', 'imap.example.org');
  type('wizard-imap-port', '99999');
  type('wizard-password', PASSWORD);
  btn('Verbindung testen').click();
  await settle();
  expect(api.checkAccount).not.toHaveBeenCalled();
  expect(root.textContent).toContain('Bitte einen gültigen Port angeben.');
});

test('nothing is saved before Next; Next adds the account once and drops the password from the page', async () => {
  let release!: (a: AccountStatus) => void;
  vi.mocked(api.addAccount).mockReturnValue(new Promise((r) => { release = r; }));
  await toSignIn();
  await fillAndTest();
  expect(api.addAccount).not.toHaveBeenCalled();
  const next = btn('Weiter');
  next.click();
  next.click();
  expect(api.addAccount).toHaveBeenCalledTimes(1);
  expect(vi.mocked(api.addAccount).mock.calls[0][0]).toMatchObject({ address: 'anna@example.com', password: PASSWORD });
  release(account);
  await settle();
  expect(current()).toContain('Indizieren');
  for (const i of document.querySelectorAll('input')) expect(i.value).not.toContain('abcd');
  expect(document.body.innerHTML).not.toContain('abcd');
});

test('a refused addAccount stays on the sign-in step and shows the error', async () => {
  vi.mocked(api.addAccount).mockRejectedValue({ code: 'duplicate' });
  await toSignIn();
  await fillAndTest();
  btn('Weiter').click();
  await settle();
  expect(current()).toContain('Anmelden');
  expect(root.textContent).toContain('Dieses Konto ist bereits verbunden.');
  expect(btn('Weiter').disabled).toBe(false);
});

test('Back goes to the previous step before the account exists', async () => {
  await toSignIn();
  btn('Zurück').click();
  expect(current()).toContain('Anbieter');
  btn('Zurück').click();
  expect(current()).toContain('Willkommen');
});

async function toIndexStep(): Promise<void> {
  await toSignIn();
  await fillAndTest();
  btn('Weiter').click();
  await settle();
}

test('the indexing step shows the model download and the mail progress, and Next is available at once', async () => {
  await toIndexStep();
  const bars = root.querySelectorAll('wa-progress-bar');
  expect(bars.length).toBe(2);
  expect(root.textContent).toContain('100,0 MB');
  expect(root.textContent).toContain('100 / 400');
  expect(root.textContent).toContain('im Hintergrund');
  expect(root.textContent).toContain('MCP');
  expect(btn('Weiter').disabled).toBe(false);
});

test('the indexing step follows index events', async () => {
  let cb!: (o: IndexOverview) => void;
  vi.mocked(api.onIndex).mockImplementation((c) => { cb = c; return Promise.resolve(() => {}); });
  await toIndexStep();
  cb({ ...overview, model_state: 'ready', index: { ...overview.index, indexed: 400, pending_index: 0 } });
  expect(root.textContent).toContain('400 / 400');
});

test('the agent step creates a key and shows the command with the bridge path and the JSON', async () => {
  vi.mocked(api.createMcpClient).mockResolvedValue({
    client: { id: 1, name: 'Claude Code', created_at: 1, last_used_at: null, revoked_at: null }, token: 'mb_secret',
  });
  await toIndexStep();
  btn('Weiter').click();
  expect(input('wizard-agent-name').value).toBe('Claude Code');
  btn('Schlüssel erstellen').click();
  await settle();
  expect(api.createMcpClient).toHaveBeenCalledWith('Claude Code', [{ accountId: 1, level: 1 }]);
  const text = root.textContent!;
  expect(text).toContain('claude mcp add mailbrain --env MAILBRAIN_TOKEN=mb_secret -- "C:\\Programme\\Mailbrain\\mailbrain-mcp-stdio.exe"');
  expect(text).toContain('"mcpServers"');
  btn('Kopieren & fertig').click();
  await settle();
  expect(clipboard.writeText).toHaveBeenCalledWith(expect.stringContaining('MAILBRAIN_TOKEN=mb_secret'));
  expect(done).toHaveBeenCalledTimes(1);
});

test('Copy & finish stays when copying fails', async () => {
  vi.mocked(api.createMcpClient).mockResolvedValue({
    client: { id: 1, name: 'Claude Code', created_at: 1, last_used_at: null, revoked_at: null }, token: 'mb_secret',
  });
  clipboard.writeText.mockRejectedValue(new Error('no'));
  await toIndexStep();
  btn('Weiter').click();
  btn('Schlüssel erstellen').click();
  await settle();
  btn('Kopieren & fertig').click();
  await settle();
  expect(done).not.toHaveBeenCalled();
  expect(root.textContent).toContain('Kopieren war nicht möglich.');
});

test('disposing the wizard empties its root', async () => {
  mount();
  dispose();
  expect(root.children.length).toBe(0);
});

// --- add-account dialog ---

const dialog = () => document.body.querySelector<HTMLElement>('.add-account-dialog');

test('the add-account dialog shows the provider and sign-in steps and Cancel leaves no trace', async () => {
  const added = vi.fn();
  openAddAccountDialog(added);
  const d = dialog()!;
  expect(d).not.toBeNull();
  expect(d.querySelectorAll('[data-provider]').length).toBe(2);
  btn('Abbrechen', d).click();
  expect(dialog()).toBeNull();
  expect(api.checkAccount).not.toHaveBeenCalled();
  expect(api.addAccount).not.toHaveBeenCalled();
  expect(added).not.toHaveBeenCalled();
});

test('the add-account dialog checks, adds and reports the new account', async () => {
  const added = vi.fn();
  openAddAccountDialog(added);
  const d = dialog()!;
  pick('gmail', d);
  btn('Weiter', d).click();
  type('wizard-address', 'bea@example.com', d);
  type('wizard-password', PASSWORD, d);
  expect(btn('Konto hinzufügen', d).disabled).toBe(true);
  btn('Verbindung testen', d).click();
  await settle();
  btn('Konto hinzufügen', d).click();
  await settle();
  expect(api.addAccount).toHaveBeenCalledTimes(1);
  expect(added).toHaveBeenCalledWith(account);
  expect(dialog()).toBeNull();
  expect(document.body.innerHTML).not.toContain('abcd');
});

test('the add-account dialog shows a refusal and stays open', async () => {
  vi.mocked(api.addAccount).mockRejectedValue({ code: 'duplicate' });
  const added = vi.fn();
  openAddAccountDialog(added);
  const d = dialog()!;
  pick('imap', d);
  btn('Weiter', d).click();
  type('wizard-address', 'bea@example.com', d);
  type('wizard-imap-host', 'imap.example.org', d);
  type('wizard-password', PASSWORD, d);
  btn('Verbindung testen', d).click();
  await settle();
  btn('Konto hinzufügen', d).click();
  await settle();
  expect(added).not.toHaveBeenCalled();
  expect(d.textContent).toContain('Dieses Konto ist bereits verbunden.');
  expect(dialog()).not.toBeNull();
});

test('Other sends its own server and SMTP fields; an edited SMTP host stays', async () => {
  await toSignIn('imap');
  type('wizard-address', 'anna@example.org');
  type('wizard-imap-host', 'imap.example.org');
  type('wizard-smtp-host', 'relay.example.org');
  type('wizard-imap-host', 'imap.example.net');
  type('wizard-smtp-port', '587');
  input('wizard-smtp-security').value = 'starttls';
  type('wizard-password', PASSWORD);
  btn('Verbindung testen').click();
  await settle();
  expect(api.checkAccount).toHaveBeenCalledWith({
    address: 'anna@example.org', imap_host: 'imap.example.net', imap_port: 993,
    username: 'anna@example.org', password: PASSWORD,
    smtp_host: 'relay.example.org', smtp_port: 587, smtp_security: 'starttls',
  });
});

test('an invalid SMTP port is reported and nothing is sent', async () => {
  await toSignIn('imap');
  type('wizard-address', 'anna@example.org');
  type('wizard-imap-host', 'imap.example.org');
  type('wizard-smtp-port', '0');
  type('wizard-password', PASSWORD);
  btn('Verbindung testen').click();
  await settle();
  expect(api.checkAccount).not.toHaveBeenCalled();
  expect(root.textContent).toContain('Bitte einen gültigen SMTP-Port angeben.');
});

test('an answer for values that were edited meanwhile does not enable Next', async () => {
  let release!: (c: { folders: number; inbox_messages: number; smtp: 'ok' }) => void;
  vi.mocked(api.checkAccount).mockReturnValue(new Promise((r) => { release = r; }));
  await toSignIn();
  type('wizard-address', 'anna@example.com');
  type('wizard-password', PASSWORD);
  btn('Verbindung testen').click();
  type('wizard-password', 'other');
  release({ folders: 1, inbox_messages: 1, smtp: 'ok' });
  await settle();
  expect(btn('Weiter').disabled).toBe(true);
  expect(root.querySelector<HTMLElement>('.wizard-alert.ok')!.hidden).toBe(true);
});

test('the wizard is English when the language is English', async () => {
  setLanguage('en');
  mount();
  btn('Next').click();
  pick('gmail');
  btn('Next').click();
  expect(root.textContent).toContain('Connect a Gmail account');
  expect(btn('Test connection')).toBeDefined();
  expect(btn('Back')).toBeDefined();
});

test('the add-account dialog cannot be cancelled while the account is being added', async () => {
  let resolveAdd!: (a: AccountStatus) => void;
  vi.mocked(api.addAccount).mockImplementation(() => new Promise<AccountStatus>((r) => { resolveAdd = r; }));
  const added = vi.fn();
  openAddAccountDialog(added);
  const d = dialog()!;
  pick('gmail', d);
  btn('Weiter', d).click();
  type('wizard-address', 'bea@example.com', d);
  type('wizard-password', PASSWORD, d);
  btn('Verbindung testen', d).click();
  await settle();
  btn('Konto hinzufügen', d).click();
  await settle();
  expect(btn('Abbrechen', d).disabled).toBe(true);
  expect(btn('Zurück', d).disabled).toBe(true);
  const hide = new CustomEvent('wa-hide', { cancelable: true, bubbles: true });
  d.dispatchEvent(hide);
  expect(hide.defaultPrevented).toBe(true);
  btn('Abbrechen', d).click();
  expect(dialog()).not.toBeNull();
  resolveAdd(account);
  await settle();
  expect(added).toHaveBeenCalledTimes(1);
  expect(dialog()).toBeNull();
});

test('the wizard sign-in step disables Back while the account is being added', async () => {
  vi.mocked(api.addAccount).mockImplementation(() => new Promise<AccountStatus>(() => {}));
  await toSignIn('gmail');
  type('wizard-address', 'bea@example.com');
  type('wizard-password', PASSWORD);
  btn('Verbindung testen').click();
  await settle();
  btn('Weiter').click();
  await settle();
  expect(btn('Zurück').disabled).toBe(true);
});

test('the agent key is shown even when the index status call fails', async () => {
  vi.mocked(api.createMcpClient).mockResolvedValue({
    client: { id: 1, name: 'Claude Code', created_at: 1, last_used_at: null, revoked_at: null }, token: 'mb_secret',
  });
  await toIndexStep();
  btn('Weiter').click();
  vi.mocked(api.getIndexStatus).mockRejectedValue(new Error('boom'));
  btn('Schlüssel erstellen').click();
  await settle();
  expect(api.createMcpClient).toHaveBeenCalledTimes(1);
  expect(root.textContent).toContain('mb_secret');
  expect(root.textContent).not.toContain('--transport http mailbrain  ');
});

test('without a bridge and without a server the agent step shows the key and a message, not a broken command', async () => {
  vi.mocked(api.createMcpClient).mockResolvedValue({
    client: { id: 1, name: 'Claude Code', created_at: 1, last_used_at: null, revoked_at: null }, token: 'mb_secret',
  });
  await toIndexStep();
  btn('Weiter').click();
  vi.mocked(api.getIndexStatus).mockResolvedValue({ ...overview, stdio_path: null, mcp_url: null });
  btn('Schlüssel erstellen').click();
  await settle();
  expect(root.textContent).toContain('mb_secret');
  expect(root.textContent).not.toContain('claude mcp add');
  expect(root.textContent).toContain('MCP-Server');
});

test('wizard_preselects_read_for_the_new_mailbox', async () => {
  vi.mocked(api.getStatus).mockResolvedValue([
    account, { ...account, account_id: 2, address: 'anna@example.org' },
  ]);
  vi.mocked(api.createMcpClient).mockResolvedValue({
    client: { id: 1, name: 'Claude Code', created_at: 1, last_used_at: null, revoked_at: null }, token: 'mb_secret',
  });
  await toIndexStep();
  btn('Weiter').click();
  await settle();
  const selects = [...root.querySelectorAll<HTMLSelectElement>('.wizard-agent select')];
  expect(selects.map((s) => [s.getAttribute('aria-label'), s.value])).toEqual([
    ['anna@example.com', '1'], ['anna@example.org', '0'],
  ]);
  selects[0]!.value = '2';
  btn('Schlüssel erstellen').click();
  await settle();
  expect(api.createMcpClient).toHaveBeenCalledWith('Claude Code', [{ accountId: 1, level: 2 }]);
});

test('the wizard agent step still offers the new mailbox when the status call fails', async () => {
  vi.mocked(api.createMcpClient).mockResolvedValue({
    client: { id: 1, name: 'Claude Code', created_at: 1, last_used_at: null, revoked_at: null }, token: 'mb_secret',
  });
  await toIndexStep();
  vi.mocked(api.getStatus).mockRejectedValue(new Error('boom'));
  btn('Weiter').click();
  await settle();
  expect([...root.querySelectorAll<HTMLSelectElement>('.wizard-agent select')].map((s) => s.value)).toEqual(['1']);
});

const change = (select: HTMLSelectElement, value: string) => {
  select.value = value;
  select.dispatchEvent(new Event('change', { bubbles: true }));
};

test('a level chosen before the status arrives stays when the rows are rebuilt', async () => {
  vi.mocked(api.createMcpClient).mockResolvedValue({
    client: { id: 1, name: 'Claude Code', created_at: 1, last_used_at: null, revoked_at: null }, token: 'mb_secret',
  });
  await toIndexStep();
  let answer: (list: AccountStatus[]) => void = () => {};
  vi.mocked(api.getStatus).mockReturnValue(new Promise((r) => (answer = r)));
  btn('Weiter').click();
  const first = root.querySelector<HTMLSelectElement>('.wizard-agent select')!;
  expect(first.value).toBe('1');
  change(first, '0');
  answer([account, { ...account, account_id: 2, address: 'anna@example.org' }]);
  await settle();
  const selects = [...root.querySelectorAll<HTMLSelectElement>('.wizard-agent select')];
  expect(selects.map((s) => [s.getAttribute('aria-label'), s.value])).toEqual([
    ['anna@example.com', '0'], ['anna@example.org', '0'],
  ]);
  btn('Schlüssel erstellen').click();
  await settle();
  expect(api.createMcpClient).toHaveBeenCalledWith('Claude Code', []);
});

test('full access in the wizard agent step needs a confirmation', async () => {
  vi.mocked(api.getStatus).mockResolvedValue([
    account, { ...account, account_id: 2, address: 'anna@example.org' },
  ]);
  vi.mocked(api.createMcpClient).mockResolvedValue({
    client: { id: 1, name: 'Claude Code', created_at: 1, last_used_at: null, revoked_at: null }, token: 'mb_secret',
  });
  await toIndexStep();
  btn('Weiter').click();
  await settle();
  const box = () => root.querySelector<HTMLElement>('.wizard-agent .confirm[role="group"]');
  const [mine, other] = [...root.querySelectorAll<HTMLSelectElement>('.wizard-agent select')];
  change(other!, '3');
  expect(other!.value).toBe('0');
  btn('Abbrechen', box()!).click();
  expect(box()).toBeNull();
  expect(other!.value).toBe('0');
  change(mine!, '3');
  expect(mine!.value).toBe('1');
  btn('Erhöhen', box()!).click();
  expect(box()).toBeNull();
  expect(mine!.value).toBe('3');
  btn('Schlüssel erstellen').click();
  await settle();
  expect(api.createMcpClient).toHaveBeenCalledWith('Claude Code', [{ accountId: 1, level: 3 }]);
});
