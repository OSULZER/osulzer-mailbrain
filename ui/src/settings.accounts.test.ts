import { beforeEach, expect, test, vi } from 'vitest';
import type { AccountSettings, AccountStatus } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      ...real.api,
      getStatus: m(), getAccountSettings: m(), setPermissionLevel: m(), setDisplayName: m(),
      addAllowedRecipient: m(), getAttachmentSettings: m(), getInstructionsSettings: m(),
      removeAccount: m(), addAccount: m(), getLlmSettings: m(),
    },
  };
});

const { api } = await import('./api');
const { mountSettings, resetSettingsSelection } = await import('./settings');
const { removeConfirmText } = await import('./status');

const settle = () => new Promise((r) => setTimeout(r, 0));

const acc = (id: number, address: string, over: Partial<AccountStatus> = {}): AccountStatus =>
  ({ account_id: id, address, sync_state: 'idle', ...over }) as AccountStatus;

const A = acc(7, 'anna@b.at');
const B = acc(8, 'bea@c.at', { sync_state: 'auth_failed' });

const base = (over: Partial<AccountSettings> = {}): AccountSettings => ({
  permission_level: 1,
  display_name: null,
  smtp: { host: 'smtp.b.at', port: 465, security: 'tls' },
  signatures: [],
  allowed_recipients: [],
  folder_roles: [],
  folders: [],
  instructions: null,
  processed_keyword: false,
  mail_language: null,
  ...over,
});

const sig = (id: number, name: string) => ({
  id, account_id: 8, name, text: `Gruß ${name}`, html: null, is_default: false, created_at: 1, image_count: 0, source: null,
});

const SETTINGS: Record<number, AccountSettings> = {
  7: base({ display_name: 'Anna' }),
  8: base({ permission_level: 3, display_name: 'Bea', signatures: [sig(1, 'Bea-Signatur')] }),
  9: base({ display_name: 'Neu' }),
};

beforeEach(() => {
  vi.resetAllMocks();
  resetSettingsSelection();
  document.body.replaceChildren();
  vi.mocked(api.getStatus).mockResolvedValue([A, B]);
  vi.mocked(api.getAccountSettings).mockImplementation(async (id) => SETTINGS[id]!);
  vi.mocked(api.getAttachmentSettings).mockResolvedValue({
    max_mb: 25, save_dir: null, default_save_dir: 'C:\\x', cache_bytes: 0, cache_limit_bytes: 1,
  });
  vi.mocked(api.getInstructionsSettings).mockResolvedValue({ general: null });
  vi.mocked(api.getLlmSettings).mockResolvedValue({ base_url: null, model: null, has_api_key: false, is_private: true, char_budget: 30000, no_thinking: false });
});

async function open(onChanged = vi.fn()) {
  const root = document.createElement('div');
  document.body.append(root);
  const panel = mountSettings(root, onChanged);
  await settle();
  return { root, panel, onChanged };
}

const btn = (root: HTMLElement, text: string) =>
  [...root.querySelectorAll('button')].find((b) => b.textContent === text || b.getAttribute('aria-label') === text)!;

const byLabel = <T extends HTMLElement>(root: HTMLElement, text: string): T => {
  const label = [...root.querySelectorAll('label')].find((l) => l.textContent === text)!;
  return root.querySelector<T>(`#${label.htmlFor}`)!;
};

const alerts = (root: HTMLElement) =>
  [...root.querySelectorAll<HTMLElement>('.error[role="alert"]')].filter((e) => !e.hidden).map((e) => e.textContent);

const heading = (root: HTMLElement) => root.querySelector('#set-page-title')?.textContent;
const nav = (root: HTMLElement) => root.querySelector<HTMLElement>('nav[aria-label="Einstellungen"]')!;
const navSelect = (root: HTMLElement) => root.querySelector<HTMLSelectElement>('#set-nav-select')!;
const current = (root: HTMLElement) => nav(root).querySelector('[aria-current="page"]')?.id;
const level = (root: HTMLElement) =>
  root.querySelector<HTMLInputElement>('input[name="permission-level"]:checked')?.value;
const manage = (root: HTMLElement) => root.querySelector<HTMLElement>('section[aria-labelledby="set-accounts-title"]')!;

const accountSelect = (root: HTMLElement) => root.querySelector<HTMLSelectElement>('#set-account-select')!;

/** Chooses an account at the top. */
async function switchTo(root: HTMLElement, id: number) {
  accountSelect(root).value = String(id);
  accountSelect(root).dispatchEvent(new Event('change', { bubbles: true }));
  await settle();
}

/** Opens a page of an account through the menu, choosing the account first when needed. */
async function go(root: HTMLElement, id: number, page: string) {
  if (!root.querySelector(`#set-nav-${id}-${page}`)) await switchTo(root, id);
  root.querySelector<HTMLElement>(`#set-nav-${id}-${page}`)!.click();
  await settle();
}

function submitSender(root: HTMLElement) {
  byLabel(root, 'Anzeigename').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
}

test('the account choice at the top decides whose pages the menu shows', async () => {
  const { root } = await open();
  const box = root.querySelector<HTMLElement>('.settings-account')!;
  expect(box.hidden).toBe(false);
  // First thing on the page, before both menus.
  expect(root.firstElementChild?.nextElementSibling).toBe(box);
  expect([...accountSelect(root).options].map((o) => o.textContent)).toEqual(['anna@b.at', 'bea@c.at']);
  expect(accountSelect(root).value).toBe('7');
  expect(box.textContent).toContain('2 Konten');
  expect([...nav(root).querySelectorAll('h3')].map((h) => h.textContent)).toEqual(['Allgemein', 'Konten', 'anna@b.at']);
  const groupsOf = [...nav(root).querySelectorAll('.settings-nav-group')]
    .map((g) => [...g.querySelectorAll('button')].map((b) => b.textContent));
  const seven = ['Verbindung & Absender', 'Rechte & Empfänger', 'Signaturen', 'Ordner', 'Anweisungen', 'Schreibstil', 'Bearbeitet-Markierung'];
  expect(groupsOf).toEqual([['Sprache', 'Start', 'Updates', 'Anhänge', 'Anweisungen für Agents', 'Sprachmodell'], ['Konten verwalten'], seven]);
  expect(nav(root).querySelector('#set-nav-8-keyword')).toBeNull();
  expect(current(root)).toBe('set-nav-accounts');
  expect(nav(root).querySelectorAll('[aria-current]')).toHaveLength(1);
  expect(manage(root)).not.toBeNull();
});

test('switching the account keeps the kind of page, from an app page it opens the account', async () => {
  const { root } = await open();
  await switchTo(root, 8);
  expect(heading(root)).toBe('Verbindung & Absender – bea@c.at');
  expect([...nav(root).querySelectorAll('h3')].map((h) => h.textContent)).toEqual(['Allgemein', 'Konten', 'bea@c.at']);
  await go(root, 8, 'signatures');
  await switchTo(root, 7);
  expect(heading(root)).toBe('Signaturen – anna@b.at');
  expect(current(root)).toBe('set-nav-7-signatures');
  // An app page keeps the chosen account in the menu.
  root.querySelector<HTMLElement>('#set-nav-llm')!.click();
  await settle();
  expect(accountSelect(root).value).toBe('7');
  expect(nav(root).querySelector('#set-nav-7-style')).not.toBeNull();
});

test('without an account the menu still offers Allgemein and Konten', async () => {
  vi.mocked(api.getStatus).mockResolvedValue([]);
  const { root } = await open();
  expect(root.querySelector<HTMLElement>('.settings-account')!.hidden).toBe(true);
  expect([...nav(root).querySelectorAll('h3')].map((h) => h.textContent)).toEqual(['Allgemein', 'Konten']);
  expect(manage(root)).not.toBeNull();
});

test('choosing an account page mounts only its sections', async () => {
  const { root } = await open();
  await go(root, 7, 'rights');
  expect(heading(root)).toBe('Rechte & Empfänger – anna@b.at');
  expect([...root.querySelectorAll('h2')].map((h) => h.textContent))
    .toEqual(['Rechte & Empfänger – anna@b.at', 'Rechte-Stufe', 'Erlaubte Empfänger']);
  expect(current(root)).toBe('set-nav-7-rights');
  expect(api.getAccountSettings).toHaveBeenLastCalledWith(7);
  expect(root.querySelector('section[aria-labelledby="set-accounts-title"]')).toBeNull();
  expect(level(root)).toBe('1');

  await go(root, 8, 'connection');
  expect(api.getAccountSettings).toHaveBeenLastCalledWith(8);
  expect(heading(root)).toBe('Verbindung & Absender – bea@c.at');
  expect(byLabel<HTMLInputElement>(root, 'Anzeigename').value).toBe('Bea');
});

test('a save of the old account answering after the switch is neither shown nor saved into the new one', async () => {
  const { root } = await open();
  await go(root, 7, 'connection');
  let finish!: (s: AccountSettings) => void;
  vi.mocked(api.setDisplayName).mockImplementationOnce(() => new Promise((r) => { finish = r; }));
  byLabel<HTMLInputElement>(root, 'Anzeigename').value = 'Alt-Name';
  submitSender(root);
  expect(api.setDisplayName).toHaveBeenCalledWith(7, 'Alt-Name');

  await go(root, 8, 'connection');
  finish(base({ display_name: 'Alt-Name', permission_level: 2 }));
  await settle();

  expect(heading(root)).toBe('Verbindung & Absender – bea@c.at');
  expect(byLabel<HTMLInputElement>(root, 'Anzeigename').value).toBe('Bea');
  vi.mocked(api.setDisplayName).mockResolvedValue(base({ display_name: 'Bea' }));
  submitSender(root);
  await settle();
  expect(vi.mocked(api.setDisplayName).mock.calls).toEqual([[7, 'Alt-Name'], [8, 'Bea']]);
});

test('drafts and an open confirmation of the old account are gone after the switch', async () => {
  const { root } = await open();
  await go(root, 7, 'rights');
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'halb@';
  const r2 = root.querySelector<HTMLInputElement>('input[name="permission-level"][value="2"]')!;
  r2.checked = true;
  r2.dispatchEvent(new Event('change', { bubbles: true }));
  expect(root.textContent).toContain('Wirklich erhöhen?');

  await go(root, 8, 'rights');
  expect(byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value).toBe('');
  expect(level(root)).toBe('3');
  expect(root.textContent).not.toContain('Wirklich erhöhen?');
  expect(root.querySelector('.settings-content')!.textContent).not.toContain('anna@b.at');
});

test('an error of the old account answering after the switch is not shown', async () => {
  const { root } = await open();
  await go(root, 7, 'connection');
  let fail!: (e: unknown) => void;
  vi.mocked(api.setDisplayName).mockImplementationOnce(() => new Promise((_, rej) => { fail = rej; }));
  submitSender(root);
  await go(root, 8, 'connection');
  fail('Kein Zugriff.');
  await settle();
  expect(alerts(root)).toEqual([]);
});

test('a late settings answer of a page switched away from is not shown', async () => {
  const { root } = await open();
  let late!: (s: AccountSettings) => void;
  vi.mocked(api.getAccountSettings).mockImplementationOnce(() => new Promise((r) => { late = r; }));
  await go(root, 8, 'connection');
  await go(root, 7, 'connection');
  late(SETTINGS[8]!);
  await settle();
  expect(heading(root)).toBe('Verbindung & Absender – anna@b.at');
  expect(byLabel<HTMLInputElement>(root, 'Anzeigename').value).toBe('Anna');
});

test('selection survives remount', async () => {
  const first = await open();
  await go(first.root, 8, 'signatures');
  first.panel.dispose();

  const again = await open();
  expect(current(again.root)).toBe('set-nav-8-signatures');
  expect(heading(again.root)).toBe('Signaturen – bea@c.at');
  expect(again.root.textContent).toContain('Bea-Signatur');
  again.panel.dispose();

  vi.mocked(api.getStatus).mockResolvedValue([A]);
  const third = await open();
  expect(current(third.root)).toBe('set-nav-accounts');
  expect(heading(third.root)).toBeUndefined();
  expect(manage(third.root)).not.toBeNull();
});

test('update with the same accounts keeps the page and its drafts', async () => {
  const { root, panel } = await open();
  await go(root, 7, 'connection');
  const input = byLabel<HTMLInputElement>(root, 'Anzeigename');
  input.value = 'Halb';
  const calls = vi.mocked(api.getAccountSettings).mock.calls.length;
  panel.update([A, B]);
  panel.update([acc(7, 'anna@b.at', { sync_state: 'syncing' }), B]);
  expect(byLabel<HTMLInputElement>(root, 'Anzeigename')).toBe(input);
  expect(input.value).toBe('Halb');
  expect(vi.mocked(api.getAccountSettings).mock.calls.length).toBe(calls);
});

test('resizing across 700px changes nothing in the DOM: both menus stay, no remount', async () => {
  const { root } = await open();
  await go(root, 7, 'connection');
  const input = byLabel<HTMLInputElement>(root, 'Anzeigename');
  input.value = 'Halb';
  window.dispatchEvent(new Event('resize'));
  await settle();
  expect(byLabel<HTMLInputElement>(root, 'Anzeigename')).toBe(input);
  expect(input.value).toBe('Halb');
  expect(nav(root)).not.toBeNull();
  expect(navSelect(root)).not.toBeNull();
});

test('select mirrors the menu', async () => {
  const { root } = await open();
  expect(navSelect(root).value).toBe('accounts');
  expect([...navSelect(root).querySelectorAll('optgroup')].map((g) => g.label)).toEqual(['Allgemein', 'Konten', 'anna@b.at']);
  await switchTo(root, 8);
  expect([...navSelect(root).querySelectorAll('optgroup')].map((g) => g.label)).toEqual(['Allgemein', 'Konten', 'bea@c.at']);
  navSelect(root).value = 'account:8:rights';
  navSelect(root).dispatchEvent(new Event('change', { bubbles: true }));
  await settle();
  expect(current(root)).toBe('set-nav-8-rights');
  expect(heading(root)).toBe('Rechte & Empfänger – bea@c.at');
  await go(root, 7, 'folders');
  expect(navSelect(root).value).toBe('account:7:folders');
});

test('the app-wide pages are reachable through the menu and keep their drafts', async () => {
  const { root } = await open();
  root.querySelector<HTMLElement>('#set-nav-attachments')!.click();
  await settle();
  expect(root.querySelector('#set-att-title')!.textContent).toBe('Anhänge');
  const limit = root.querySelector<HTMLInputElement>('#set-att-max')!;
  limit.value = '77';
  limit.dispatchEvent(new Event('input', { bubbles: true }));
  root.querySelector<HTMLElement>('#set-nav-instructions')!.click();
  await settle();
  expect(root.querySelector('#set-att-title')).toBeNull();
  expect(root.querySelector('#set-ins-title')!.textContent).toBe('Anweisungen für Agents');
  root.querySelector<HTMLElement>('#set-nav-attachments')!.click();
  expect(root.querySelector<HTMLInputElement>('#set-att-max')!.value).toBe('77');
});

test('Konten verwalten lists the accounts with their state', async () => {
  const { root } = await open();
  const rows = [...manage(root).querySelectorAll('li')].map((li) => li.textContent);
  expect(rows[0]).toContain('anna@b.at');
  expect(rows[0]).toContain('Aktuell');
  expect(rows[1]).toContain('bea@c.at');
  expect(rows[1]).toContain('Anmeldung fehlgeschlagen');
});

test('removing needs the confirmation with the status card text; Abbrechen removes nothing', async () => {
  const { root, onChanged } = await open();
  btn(root, 'Konto bea@c.at entfernen').click();
  const box = manage(root).querySelector('.confirm')!;
  expect(box.querySelector('p')!.textContent).toBe(removeConfirmText('bea@c.at'));
  expect(removeConfirmText('bea@c.at')).toBe(
    'Konto „bea@c.at“ entfernen? Mailbrain löscht seinen lokalen Index, seine Einstellungen (Rechte-Stufe, '
    + 'Signaturen, erlaubte Empfänger, Anweisungen, Schreibstil) und das gespeicherte Passwort. Am Mailserver wird nichts '
    + 'gelöscht, auch Entwürfe bleiben dort.',
  );
  btn(box as HTMLElement, 'Abbrechen').click();
  expect(manage(root).querySelector('.confirm')).toBeNull();
  expect(api.removeAccount).not.toHaveBeenCalled();
  expect(onChanged).not.toHaveBeenCalled();
});

test('removing a not open account keeps the open page', async () => {
  const { root, onChanged } = await open();
  vi.mocked(api.removeAccount).mockResolvedValue(undefined);
  btn(root, 'Konto bea@c.at entfernen').click();
  btn(manage(root).querySelector<HTMLElement>('.confirm')!, 'Entfernen').click();
  await settle();
  expect(api.removeAccount).toHaveBeenCalledWith(8);
  expect(onChanged).toHaveBeenCalledTimes(1);
  expect(manage(root).textContent).not.toContain('bea@c.at');
  expect([...nav(root).querySelectorAll('h3')].map((h) => h.textContent)).toEqual(['Allgemein', 'Konten', 'anna@b.at']);
  expect(current(root)).toBe('set-nav-accounts');
});

test('removing the open account goes to Konten verwalten', async () => {
  const { root, panel } = await open();
  await go(root, 8, 'signatures');
  expect(root.textContent).toContain('Bea-Signatur');
  panel.update([A]);
  await settle();
  expect(current(root)).toBe('set-nav-accounts');
  expect(heading(root)).toBeUndefined();
  expect(manage(root)).not.toBeNull();
  expect(root.textContent).not.toContain('Bea-Signatur');
  expect(root.textContent).not.toContain('bea@c.at');
  expect(navSelect(root).value).toBe('accounts');
});

test('removing the last account leaves no account group and does not crash', async () => {
  vi.mocked(api.getStatus).mockResolvedValue([A]);
  const { root, onChanged } = await open();
  vi.mocked(api.removeAccount).mockResolvedValue(undefined);
  btn(root, 'Konto anna@b.at entfernen').click();
  btn(manage(root).querySelector<HTMLElement>('.confirm')!, 'Entfernen').click();
  await settle();
  expect(onChanged).toHaveBeenCalledTimes(1);
  expect([...nav(root).querySelectorAll('h3')].map((h) => h.textContent)).toEqual(['Allgemein', 'Konten']);
  expect(root.querySelector('#set-page-title')).toBeNull();
});

test('the confirmation names the address; after the removal the focus is on Konto hinzufügen', async () => {
  const { root } = await open();
  vi.mocked(api.removeAccount).mockResolvedValue(undefined);
  btn(root, 'Konto bea@c.at entfernen').click();
  const box = manage(root).querySelector<HTMLElement>('.confirm')!;
  expect(box.getAttribute('role')).toBe('group');
  expect(box.getAttribute('aria-label')).toBe('Konto bea@c.at entfernen');
  const yes = btn(box, 'Entfernen');
  yes.focus();
  yes.click();
  await settle();
  expect(document.activeElement).toBe(btn(root, 'Konto hinzufügen'));
});

test('with the add form open the focus goes to its provider select after a removal', async () => {
  const { root } = await open();
  vi.mocked(api.removeAccount).mockResolvedValue(undefined);
  btn(root, 'Konto hinzufügen').click();
  btn(root, 'Konto bea@c.at entfernen').click();
  const yes = btn(manage(root).querySelector<HTMLElement>('.confirm')!, 'Entfernen');
  yes.focus();
  yes.click();
  await settle();
  expect(document.activeElement).toBe(manage(root).querySelector('#account-provider'));
});

test('a refused removal shows the error and keeps the account', async () => {
  const { root, onChanged } = await open();
  vi.mocked(api.removeAccount).mockRejectedValue('Konto nicht gefunden.');
  btn(root, 'Konto bea@c.at entfernen').click();
  btn(manage(root).querySelector<HTMLElement>('.confirm')!, 'Entfernen').click();
  await settle();
  expect(alerts(manage(root))).toEqual(['Konto nicht gefunden.']);
  expect(manage(root).textContent).toContain('bea@c.at');
  expect(onChanged).not.toHaveBeenCalled();
});

test('Konto hinzufügen shows the form with Abbrechen', async () => {
  const { root } = await open();
  btn(root, 'Konto hinzufügen').click();
  const form = manage(root).querySelector('form')!;
  expect(form).not.toBeNull();
  expect(btn(root, 'Konto hinzufügen')).toBeUndefined();
  btn(form, 'Abbrechen').click();
  expect(manage(root).querySelector('form')).toBeNull();
  expect(btn(root, 'Konto hinzufügen')).toBeDefined();
});

test('adding an account selects its first page and closes the form', async () => {
  const { root, onChanged } = await open();
  btn(root, 'Konto hinzufügen').click();
  const form = manage(root).querySelector('form')!;
  const set = (id: string, v: string) => { form.querySelector<HTMLInputElement>(`#${id}`)!.value = v; };
  set('account-address', 'neu@d.at');
  set('account-host', 'imap.d.at');
  set('account-username', 'neu@d.at');
  set('account-password', 'geheim');
  vi.mocked(api.addAccount).mockResolvedValue(acc(9, 'neu@d.at', { sync_state: 'syncing' }));
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(onChanged).toHaveBeenCalledTimes(1);
  expect(root.querySelector('#account-address')).toBeNull();
  expect(current(root)).toBe('set-nav-9-connection');
  expect(heading(root)).toBe('Verbindung & Absender – neu@d.at');
  expect(api.getAccountSettings).toHaveBeenLastCalledWith(9);
  expect(byLabel<HTMLInputElement>(root, 'Anzeigename').value).toBe('Neu');
  await go(root, 9, 'connection');
  root.querySelector<HTMLElement>('#set-nav-accounts')!.click();
  expect(manage(root).querySelector('form')).toBeNull();
  expect(manage(root).textContent).toContain('neu@d.at');
});

test('update() refreshes the states in place', async () => {
  const { root, panel } = await open();
  btn(root, 'Konto hinzufügen').click();
  manage(root).querySelector<HTMLInputElement>('#account-address')!.value = 'halb@';
  panel.update([acc(7, 'anna@b.at', { sync_state: 'syncing' }), B]);
  expect(manage(root).textContent).toContain('Wird synchronisiert');
  expect(manage(root).querySelector<HTMLInputElement>('#account-address')!.value).toBe('halb@');
  expect(current(root)).toBe('set-nav-accounts');
});

test('the settings files never use innerHTML', async () => {
  const sources = import.meta.glob(['./settings.ts', './settings/*.ts'], { query: '?raw', import: 'default', eager: true });
  expect(Object.keys(sources).length).toBeGreaterThan(1);
  for (const source of Object.values(sources)) expect(source).not.toMatch(/innerHTML/);
});

test('a status list arriving after a failed first load clears the load error', async () => {
  vi.mocked(api.getStatus).mockRejectedValue('Status nicht ladbar.');
  const { root, panel } = await open();
  expect(alerts(root)).toEqual(['Status nicht ladbar.']);
  panel.update([A]);
  await settle();
  expect(alerts(root)).toEqual([]);
});

test('opening the settings loads no app-wide page until it is chosen', async () => {
  const { root } = await open();
  expect(api.getAttachmentSettings).not.toHaveBeenCalled();
  expect(api.getInstructionsSettings).not.toHaveBeenCalled();
  expect(api.getLlmSettings).not.toHaveBeenCalled();
  root.querySelector<HTMLElement>('#set-nav-attachments')!.click();
  await settle();
  expect(api.getAttachmentSettings).toHaveBeenCalledTimes(1);
  expect(api.getInstructionsSettings).not.toHaveBeenCalled();
  root.querySelector<HTMLElement>('#set-nav-llm')!.click();
  await settle();
  root.querySelector<HTMLElement>('#set-nav-attachments')!.click();
  await settle();
  expect(api.getAttachmentSettings).toHaveBeenCalledTimes(1);
  expect(api.getLlmSettings).toHaveBeenCalledTimes(1);
});
