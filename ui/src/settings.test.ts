import { beforeEach, expect, test, vi } from 'vitest';
import type { AccountSettings, AccountStatus, AttachmentSettings, InstructionsSettings, SignatureCandidate } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      ...real.api,
      getStatus: m(), getAccountSettings: m(), getAccountAccess: m(), saveSmtp: m(),
      setDisplayName: m(), createSignature: m(), updateSignature: m(), deleteSignature: m(),
      setDefaultSignature: m(), addAllowedRecipient: m(), removeAllowedRecipient: m(),
      setFolderRole: m(), listSignatureCandidates: m(), importSignature: m(),
      getAttachmentSettings: m(), setAttachmentMaxMb: m(), setAttachmentSaveDir: m(), clearAttachmentCache: m(),
      getInstructionsSettings: m(), setGeneralInstructions: m(), setAccountInstructions: m(), setProcessedKeyword: m(), setAgentKeyword: m(),
      markAllProcessed: m(),
    },
  };
});

const { api } = await import('./api');
const { mountSettings, resetSettingsSelection } = await import('./settings');
const { mountAccountSettings } = await import('./settings/account');

const settle = () => new Promise((r) => setTimeout(r, 0));

const base = (over: Partial<AccountSettings> = {}): AccountSettings => ({
  display_name: null,
  smtp: { host: 'smtp.b.at', port: 465, security: 'tls' },
  signatures: [],
  allowed_recipients: [],
  folder_roles: [
    { role: 'trash', folder_id: null, folder_path: null, source: 'none' },
    { role: 'archive', folder_id: 12, folder_path: 'INBOX.Archiv', source: 'name' },
    { role: 'drafts', folder_id: 13, folder_path: 'INBOX.Drafts', source: 'server' },
    { role: 'sent', folder_id: 14, folder_path: 'INBOX.Sent', source: 'server' },
  ],
  folders: [
    { id: 11, path: 'INBOX.Archives', role: null },
    { id: 12, path: 'INBOX.Archiv', role: 'archive' },
    { id: 13, path: 'INBOX.Drafts', role: 'drafts' },
    { id: 14, path: 'INBOX.Sent', role: 'sent' },
    { id: 15, path: 'Trash', role: 'trash' },
  ],
  instructions: null,
  processed_keyword: false,
  agent_keyword: null,
  mail_language: null,
  ...over,
});

const sig = (id: number, name: string, over = {}) => ({
  id, account_id: 7, name, text: `Gruß ${name}`, html: null, is_default: false, created_at: 1, image_count: 0, source: null, file_path: null, ...over,
});

const att = (over: Partial<AttachmentSettings> = {}): AttachmentSettings => ({
  max_mb: 25, save_dir: null, default_save_dir: 'C:\\Users\\x\\Downloads\\Mailbrain',
  cache_bytes: 30 * 1024 ** 2, cache_limit_bytes: 500 * 1024 ** 2, ...over,
});

beforeEach(() => {
  vi.resetAllMocks();
  resetSettingsSelection();
  vi.mocked(api.getStatus).mockResolvedValue([{ account_id: 7, address: 'a@b.at', sync_state: 'idle' } as AccountStatus]);
  vi.mocked(api.getAttachmentSettings).mockResolvedValue(att());
  vi.mocked(api.getInstructionsSettings).mockResolvedValue({ general: null });
  vi.mocked(api.getAccountAccess).mockResolvedValue([]);
});

async function open(s: AccountSettings = base(), address = 'a@b.at') {
  vi.mocked(api.getAccountSettings).mockResolvedValue(s);
  const root = document.createElement('div');
  document.body.append(root);
  const dispose = mountAccountSettings(root, { id: 7, address });
  await settle();
  return { root, dispose };
}

/** The general and the account instructions side by side (two mounts in one container). */
async function openBoth(s: AccountSettings) {
  const wrap = document.createElement('div');
  document.body.append(wrap);
  wrap.append((await openPage('instructions')).root, (await open(s)).root);
  return { root: wrap };
}

/** The app-wide pages through the settings menu. */
async function openPage(page: 'attachments' | 'instructions') {
  const root = document.createElement('div');
  document.body.append(root);
  const dispose = mountSettings(root);
  await settle();
  root.querySelector<HTMLElement>(`#set-nav-${page}`)!.click();
  await settle();
  return { root, dispose };
}

const btn = (root: HTMLElement, text: string) =>
  [...root.querySelectorAll('button')].find((b) => b.textContent === text || b.getAttribute('aria-label') === text)!;

const byLabel = <T extends HTMLElement>(root: HTMLElement, text: string): T => {
  const label = [...root.querySelectorAll('label')].find((l) => l.textContent === text)!;
  return root.querySelector<T>(`#${label.htmlFor}`)!;
};

const alerts = (root: HTMLElement) =>
  [...root.querySelectorAll<HTMLElement>('.error[role="alert"]')].filter((e) => !e.hidden).map((e) => e.textContent);

test('loads the settings of the account and shows all sections', async () => {
  const { root } = await open();
  expect(api.getAccountSettings).toHaveBeenCalledWith(7);
  const titles = [...root.querySelectorAll('h2')].map((h) => h.textContent);
  expect(titles).toEqual([
    'Rechte der Agents', 'Absender', 'Postausgang (SMTP)', 'Ordner', 'Signaturen',
    'Erlaubte Empfänger', 'Anweisungen', 'Bearbeitet-Markierung', 'Schlagwort für Agent-Mails',
  ]);
});

test('load errors go into the alert element', async () => {
  vi.mocked(api.getAccountSettings).mockRejectedValue('Datenbankfehler.');
  const root = document.createElement('div');
  mountAccountSettings(root, { id: 7, address: 'a@b.at' });
  await settle();
  expect(alerts(root)).toEqual(['Datenbankfehler.']);
});

test('display name is saved; empty becomes null; errors show', async () => {
  const { root } = await open(base({ display_name: 'Anna' }));
  const name = byLabel<HTMLInputElement>(root, 'Anzeigename');
  expect(name.value).toBe('Anna');
  name.value = '  ';
  vi.mocked(api.setDisplayName).mockResolvedValue(base());
  byLabel(root, 'Anzeigename').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.setDisplayName).toHaveBeenCalledWith(7, null);

  vi.mocked(api.setDisplayName).mockRejectedValue('Der Absendername darf höchstens 100 Zeichen lang sein.');
  byLabel(root, 'Anzeigename').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(alerts(root)).toEqual(['Der Absendername darf höchstens 100 Zeichen lang sein.']);
});

test('SMTP: only SSL/TLS and STARTTLS are offered; save tests the connection', async () => {
  const { root } = await open();
  const security = byLabel<HTMLSelectElement>(root, 'Verschlüsselung');
  expect([...security.options].map((o) => o.textContent)).toEqual(['SSL/TLS', 'STARTTLS']);
  byLabel<HTMLInputElement>(root, 'SMTP-Server').value = 'smtp.neu.at';
  byLabel<HTMLInputElement>(root, 'Port').value = '587';
  security.value = 'starttls';
  vi.mocked(api.saveSmtp).mockResolvedValue(base({ smtp: { host: 'smtp.neu.at', port: 587, security: 'starttls' } }));
  btn(root, 'Speichern und testen').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.saveSmtp).toHaveBeenCalledWith(7, 'smtp.neu.at', 587, 'starttls', true);
  expect(byLabel<HTMLSelectElement>(root, 'Verschlüsselung').value).toBe('starttls');
});

test('SMTP: a stored plain value shows as a disabled extra option', async () => {
  const { root } = await open(base({ smtp: { host: '127.0.0.1', port: 2525, security: 'plain' } }));
  const security = byLabel<HTMLSelectElement>(root, 'Verschlüsselung');
  expect([...security.options].map((o) => o.textContent)).toEqual(['SSL/TLS', 'STARTTLS', 'Unverschlüsselt (nur Test)']);
  expect(security.options[2]!.disabled).toBe(true);
  expect(security.value).toBe('plain');
});

test('SMTP: invalid port is not sent; a backend error is shown and the button is usable again', async () => {
  const { root } = await open();
  byLabel<HTMLInputElement>(root, 'Port').value = '70000';
  const form = btn(root, 'Speichern und testen').closest('form')!;
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  expect(api.saveSmtp).not.toHaveBeenCalled();
  expect(alerts(root)).toEqual(['Bitte einen Port zwischen 1 und 65535 angeben.']);

  byLabel<HTMLInputElement>(root, 'Port').value = '465';
  vi.mocked(api.saveSmtp).mockRejectedValue('Postausgang nicht erreichbar.');
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(alerts(root)).toEqual(['Postausgang nicht erreichbar.']);
  expect(btn(root, 'Speichern und testen').disabled).toBe(false);
});

test('signatures: list with Standard marker', async () => {
  const { root } = await open(base({
    signatures: [sig(1, 'Büro', { is_default: true, html: '<b>fett</b>' }), sig(2, 'Privat')],
  }));
  const items = [...root.querySelectorAll('li.sig')];
  expect(items).toHaveLength(2);
  expect(items[0]!.querySelector('.badge')!.textContent).toBe('Standard');
  expect(items[1]!.querySelector('.badge')).toBeNull();
  expect(root.querySelector('li.sig b')).toBeNull();
});

test('signature list shows name and origin, no text', async () => {
  const { root } = await open(base({
    signatures: [
      sig(1, 'Büro', { source: 'outlook', text: 'Geheimer Signaturtext', html: '<b>Geheim-HTML</b>' }),
      sig(2, 'Privat', { source: null, text: 'Geheimer Signaturtext', html: '<b>Geheim-HTML</b>' }),
    ],
  }));
  const sec = root.querySelector('section[aria-labelledby="set-sig-title"]')!;
  expect(sec.querySelector('pre')).toBeNull();
  expect(sec.querySelector('details')).toBeNull();
  const items = [...sec.querySelectorAll('li.sig')];
  expect(items[0]!.textContent).toContain('aus Outlook importiert');
  expect(items[1]!.textContent).not.toContain('importiert');
  for (const i of items) {
    expect(i.textContent).not.toContain('Geheim');
  }
});

test('import list shows no text preview', async () => {
  const { root } = await open();
  vi.mocked(api.listSignatureCandidates).mockResolvedValue([
    cand('tb:1', { name: 'Büro', address: 'a@b.at', image_count: 2, text_preview: 'Geheimer Vorschautext' }),
  ]);
  btn(root, 'Aus Thunderbird oder Outlook übernehmen').click();
  await settle();
  const sec = root.querySelector('section[aria-labelledby="set-sig-title"]')!;
  expect(sec.textContent).not.toContain('Geheimer Vorschautext');
  expect(sec.querySelector('pre')).toBeNull();
  const t = sec.querySelector('li.candidate')!.textContent!;
  expect(t).toContain('Büro');
  expect(t).toContain('Thunderbird');
  expect(t).toContain('a@b.at');
  expect(t).toContain('2 Bilder');
  expect(t).toContain('Übernehmen');
});

test('edit form still shows text and html', async () => {
  const { root } = await open(base({ signatures: [sig(5, 'Büro', { text: 'Der Text', html: '<b>x</b>' })] }));
  btn(root, 'Bearbeiten').click();
  expect(root.querySelector<HTMLTextAreaElement>('#set-sig-text')!.value).toBe('Der Text');
  expect(root.querySelector<HTMLTextAreaElement>('#set-sig-html')!.value).toBe('<b>x</b>');
});

test('signatures: add with name, text and optional HTML', async () => {
  const { root } = await open();
  btn(root, 'Signatur hinzufügen').click();
  byLabel<HTMLInputElement>(root, 'Name').value = 'Büro';
  byLabel<HTMLTextAreaElement>(root, 'Text').value = 'Mit Gruß';
  byLabel<HTMLTextAreaElement>(root, 'HTML (optional)').value = '<i>Gruß</i>';
  vi.mocked(api.createSignature).mockResolvedValue(base({ signatures: [sig(1, 'Büro')] }));
  root.querySelector('.signature-form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.createSignature).toHaveBeenCalledWith(7, 'Büro', 'Mit Gruß', '<i>Gruß</i>', null);
  expect(root.querySelectorAll('li.sig')).toHaveLength(1);
  expect(root.querySelector('.signature-form')).toBeNull();
});

test('submitting the signature form twice creates one signature', async () => {
  const { root } = await open();
  btn(root, 'Signatur hinzufügen').click();
  byLabel<HTMLInputElement>(root, 'Name').value = 'Büro';
  let release!: (v: AccountSettings) => void;
  vi.mocked(api.createSignature).mockReturnValue(new Promise<AccountSettings>((r) => { release = r; }));
  const form = root.querySelector('.signature-form')!;
  const save = form.querySelector<HTMLButtonElement>('button[type="submit"]')!;
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  expect(api.createSignature).toHaveBeenCalledTimes(1);
  expect(save.disabled).toBe(true);
  release(base({ signatures: [sig(1, 'Büro')] }));
  await settle();
  expect(api.createSignature).toHaveBeenCalledTimes(1);
  expect(root.querySelectorAll('li.sig')).toHaveLength(1);
});

test('signature form: the button is enabled again after a failed save', async () => {
  const { root } = await open();
  btn(root, 'Signatur hinzufügen').click();
  vi.mocked(api.createSignature).mockRejectedValue('Fehler');
  const form = root.querySelector('.signature-form')!;
  const save = form.querySelector<HTMLButtonElement>('button[type="submit"]')!;
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  expect(save.disabled).toBe(true);
  await settle();
  expect(save.disabled).toBe(false);
});

test('signatures: empty HTML is sent as null; an error keeps the form open', async () => {
  const { root } = await open();
  btn(root, 'Signatur hinzufügen').click();
  byLabel<HTMLInputElement>(root, 'Name').value = 'X';
  vi.mocked(api.createSignature).mockRejectedValue('Bitte einen Signaturtext angeben.');
  root.querySelector('.signature-form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.createSignature).toHaveBeenCalledWith(7, 'X', '', null, null);
  expect(alerts(root)).toEqual(['Bitte einen Signaturtext angeben.']);
  expect(root.querySelector('.signature-form')).not.toBeNull();
});

test('signatures: edit prefills the form and updates', async () => {
  const { root } = await open(base({ signatures: [sig(5, 'Büro', { html: '<b>x</b>' })] }));
  btn(root, 'Bearbeiten').click();
  expect(byLabel<HTMLInputElement>(root, 'Name').value).toBe('Büro');
  expect(byLabel<HTMLTextAreaElement>(root, 'HTML (optional)').value).toBe('<b>x</b>');
  byLabel<HTMLInputElement>(root, 'Name').value = 'Neu';
  vi.mocked(api.updateSignature).mockResolvedValue(base({ signatures: [sig(5, 'Neu')] }));
  root.querySelector('.signature-form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.updateSignature).toHaveBeenCalledWith(7, 5, 'Neu', 'Gruß Büro', '<b>x</b>', null);
  expect(root.querySelector('.signature-form')).toBeNull();
});

test('saving an edited signature twice sends one update', async () => {
  const { root } = await open(base({ signatures: [sig(5, 'Büro')] }));
  btn(root, 'Bearbeiten').click();
  let release!: (v: AccountSettings) => void;
  vi.mocked(api.updateSignature).mockReturnValue(new Promise<AccountSettings>((r) => { release = r; }));
  const form = root.querySelector('.signature-form')!;
  const save = form.querySelector<HTMLButtonElement>('button[type="submit"]')!;
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  expect(api.updateSignature).toHaveBeenCalledTimes(1);
  expect(save.disabled).toBe(true);
  release(base({ signatures: [sig(5, 'Büro')] }));
  await settle();
  expect(api.updateSignature).toHaveBeenCalledTimes(1);
});

test('signatures: a file path is sent and shown in the row', async () => {
  const { root } = await open(base({ signatures: [sig(5, 'Datei', { file_path: '/Users/m/sig.html' })] }));
  expect(sigSection(root).textContent).toContain('aus Datei: /Users/m/sig.html');
  vi.mocked(api.updateSignature).mockResolvedValue(base({ signatures: [sig(5, 'Datei')] }));
  root.querySelector<HTMLButtonElement>('#set-sig-5-edit')!.click();
  const file = root.querySelector<HTMLInputElement>('#set-sig-file')!;
  expect(file.value).toBe('/Users/m/sig.html');
  file.value = ' ~/neu.html ';
  root.querySelector('.signature-form')!.dispatchEvent(new Event('submit'));
  await settle();
  expect(api.updateSignature).toHaveBeenCalledWith(7, 5, 'Datei', 'Gruß Datei', null, '~/neu.html');
});

test('signatures: delete needs an inline confirmation', async () => {
  const { root } = await open(base({ signatures: [sig(5, 'Büro')] }));
  btn(root, 'Signatur Büro löschen').click();
  expect(api.deleteSignature).not.toHaveBeenCalled();
  expect(root.textContent).toContain('Signatur „Büro" wirklich löschen?');
  btn(root, 'Abbrechen').click();
  expect(root.textContent).not.toContain('wirklich löschen?');

  btn(root, 'Signatur Büro löschen').click();
  vi.mocked(api.deleteSignature).mockResolvedValue(base());
  btn(root.querySelector<HTMLElement>('.confirm')!, 'Löschen').click();
  await settle();
  expect(api.deleteSignature).toHaveBeenCalledWith(7, 5);
  expect(root.querySelectorAll('li.sig')).toHaveLength(0);
});

const sigSection = (root: HTMLElement) => root.querySelector<HTMLElement>('section[aria-labelledby="set-sig-title"]')!;

test('a signature error is gone when another signature is opened for editing', async () => {
  const { root } = await open(base({ signatures: [sig(1, 'A'), sig(2, 'B')] }));
  btn(root, 'Signatur A bearbeiten').click();
  vi.mocked(api.updateSignature).mockRejectedValue('Bitte einen Signaturtext angeben.');
  root.querySelector('.signature-form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(alerts(sigSection(root))).toEqual(['Bitte einen Signaturtext angeben.']);
  btn(root, 'Signatur B bearbeiten').click();
  expect(alerts(sigSection(root))).toEqual([]);
});

test('a signature error is gone when a deletion or a new signature is opened', async () => {
  const { root } = await open(base({ signatures: [sig(1, 'A'), sig(2, 'B')] }));
  vi.mocked(api.setDefaultSignature).mockRejectedValue('Signatur nicht gefunden.');
  btn(root, 'Signatur A als Standard').click();
  await settle();
  expect(alerts(sigSection(root))).toEqual(['Signatur nicht gefunden.']);
  btn(root, 'Signatur B löschen').click();
  expect(alerts(sigSection(root))).toEqual([]);

  btn(root, 'Signatur A als Standard').click();
  await settle();
  expect(alerts(sigSection(root))).toEqual(['Signatur nicht gefunden.']);
  btn(root, 'Signatur hinzufügen').click();
  expect(alerts(sigSection(root))).toEqual([]);
});

test('signatures: Als Standard only on non-default ones; errors show', async () => {
  const { root } = await open(base({ signatures: [sig(1, 'A', { is_default: true }), sig(2, 'B')] }));
  expect(root.querySelectorAll('button[aria-label$="als Standard"]')).toHaveLength(1);
  vi.mocked(api.setDefaultSignature).mockRejectedValue('Signatur nicht gefunden.');
  btn(root, 'Signatur B als Standard').click();
  await settle();
  expect(alerts(root)).toEqual(['Signatur nicht gefunden.']);
  vi.mocked(api.setDefaultSignature).mockResolvedValue(
    base({ signatures: [sig(1, 'A'), sig(2, 'B', { is_default: true })] }),
  );
  btn(root, 'Signatur B als Standard').click();
  await settle();
  expect(api.setDefaultSignature).toHaveBeenLastCalledWith(7, 2);
  expect(root.querySelectorAll('li.sig')[1]!.querySelector('.badge')).not.toBeNull();
});

const submitRecipient = (root: HTMLElement) =>
  root.querySelector('section[aria-labelledby="set-rcpt-title"] form')!.dispatchEvent(new Event('submit', { cancelable: true }));
const rcptConfirm = (root: HTMLElement) => root.querySelector<HTMLElement>('[aria-label="Empfänger hinzufügen"]');
const confirmRecipient = (root: HTMLElement) =>
  [...rcptConfirm(root)!.querySelectorAll('button')].find((b) => b.textContent === 'Hinzufügen')!.click();

test('recipients: adding needs a confirmation; cancel adds nothing', async () => {
  const { root } = await open();
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'x@y.at';
  submitRecipient(root);
  await settle();
  expect(api.addAllowedRecipient).not.toHaveBeenCalled();
  const box = rcptConfirm(root)!;
  expect(box.textContent).toContain(
    'Agents dürfen dann ohne Rückfrage Mails an x@y.at senden und weiterleiten. Hinzufügen?',
  );
  expect(box.textContent).not.toContain('Achtung');
  [...box.querySelectorAll('button')].find((b) => b.textContent === 'Abbrechen')!.click();
  await settle();
  expect(api.addAllowedRecipient).not.toHaveBeenCalled();
  expect(rcptConfirm(root)).toBeNull();
  expect(byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value).toBe('x@y.at');
});

test('recipients: editing the entry after opening the confirm closes it and never adds the old text', async () => {
  const { root } = await open();
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'alt@y.at';
  submitRecipient(root);
  // the section was rebuilt: the draft text is carried over into the new input
  const input = byLabel<HTMLInputElement>(root, 'Adresse oder Domain');
  expect(input.value).toBe('alt@y.at');
  const box = rcptConfirm(root)!;
  const yes = [...box.querySelectorAll('button')].find((b) => b.textContent === 'Hinzufügen')!;
  input.value = 'neu@y.at';
  input.dispatchEvent(new Event('input', { bubbles: true }));
  expect(rcptConfirm(root)).toBeNull();
  yes.click();
  await settle();
  expect(api.addAllowedRecipient).not.toHaveBeenCalled();
  // a new submit asks again, now for the new text
  submitRecipient(root);
  expect(rcptConfirm(root)!.textContent).toContain('neu@y.at');
  expect(api.addAllowedRecipient).not.toHaveBeenCalled();
});

test('recipients: a domain entry names all addresses of the domain; free-mail domains are warned about', async () => {
  const { root } = await open();
  const input = () => byLabel<HTMLInputElement>(root, 'Adresse oder Domain');
  input().value = '@firma.at';
  submitRecipient(root);
  let text = rcptConfirm(root)!.textContent!;
  expect(text).toContain('Mails an alle Adressen von firma.at senden und weiterleiten');
  expect(text).not.toContain('Achtung');
  input().value = '@GMail.com';
  submitRecipient(root);
  text = rcptConfirm(root)!.textContent!;
  expect(text).toContain('Achtung: gmail.com ist ein öffentlicher Mail-Anbieter. Jede beliebige Person kann dort eine Adresse anlegen.');
  expect(root.querySelectorAll('[aria-label="Empfänger hinzufügen"]')).toHaveLength(1);
  expect(api.addAllowedRecipient).not.toHaveBeenCalled();
  vi.mocked(api.addAllowedRecipient).mockResolvedValue(base());
  confirmRecipient(root);
  await settle();
  expect(api.addAllowedRecipient).toHaveBeenCalledWith(7, '@GMail.com');
  expect(rcptConfirm(root)).toBeNull();
});

test('recipients: a domain with a space after the @ is still warned about as gmail.com (and refused by the backend)', async () => {
  const { root } = await open();
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = '@ gmail.com';
  submitRecipient(root);
  const text = rcptConfirm(root)!.textContent!;
  // the domain is trimmed for the warning: the safe side
  expect(text).toContain('Achtung: gmail.com ist ein öffentlicher Mail-Anbieter');
  expect(api.addAllowedRecipient).not.toHaveBeenCalled();
  // the backend rejects whitespace inside an entry: after the confirm its error is shown and nothing is added
  vi.mocked(api.addAllowedRecipient).mockRejectedValue('Bitte eine Adresse wie name@firma.at oder @firma.at eingeben.');
  confirmRecipient(root);
  await settle();
  expect(api.addAllowedRecipient).toHaveBeenCalledWith(7, '@ gmail.com');
  expect(alerts(root)).toEqual(['Bitte eine Adresse wie name@firma.at oder @firma.at eingeben.']);
});

test('recipients: add (address and domain), list, remove, error and hint', async () => {
  const { root } = await open(base({
    allowed_recipients: [{ id: 3, account_id: 7, entry: '@firma.at', created_at: 1 }],
  }));
  expect(root.textContent).toContain('@firma.at');
  expect(root.textContent).toContain('Senden an andere Adressen legt stattdessen einen Entwurf an.');

  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'x@y.at';
  vi.mocked(api.addAllowedRecipient).mockResolvedValue(base({
    allowed_recipients: [
      { id: 3, account_id: 7, entry: '@firma.at', created_at: 1 },
      { id: 4, account_id: 7, entry: 'x@y.at', created_at: 2 },
    ],
  }));
  submitRecipient(root);
  await settle();
  confirmRecipient(root);
  await settle();
  expect(api.addAllowedRecipient).toHaveBeenCalledWith(7, 'x@y.at');
  expect(root.querySelectorAll('li.recipient')).toHaveLength(2);

  vi.mocked(api.addAllowedRecipient).mockRejectedValue('Bitte eine Adresse wie name@firma.at oder @firma.at eingeben.');
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'kaputt';
  submitRecipient(root);
  await settle();
  confirmRecipient(root);
  await settle();
  expect(alerts(root)).toEqual(['Bitte eine Adresse wie name@firma.at oder @firma.at eingeben.']);

  vi.mocked(api.removeAllowedRecipient).mockResolvedValue(base());
  btn(root, '@firma.at entfernen').click();
  await settle();
  expect(api.removeAllowedRecipient).toHaveBeenCalledWith(7, 3);
  expect(root.querySelectorAll('li.recipient')).toHaveLength(0);
});

test('the newest call wins when answers arrive out of order', async () => {
  const { root } = await open();
  let first!: (s: AccountSettings) => void;
  vi.mocked(api.addAllowedRecipient)
    .mockImplementationOnce(() => new Promise((r) => { first = r; }))
    .mockResolvedValueOnce(base({ allowed_recipients: [
      { id: 1, account_id: 7, entry: 'a@y.at', created_at: 1 },
      { id: 2, account_id: 7, entry: 'b@y.at', created_at: 2 },
    ] }));
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'a@y.at';
  submitRecipient(root);
  confirmRecipient(root);
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'b@y.at';
  submitRecipient(root);
  confirmRecipient(root);
  await settle();
  expect(root.querySelectorAll('li.recipient')).toHaveLength(2);
  // The older answer is overtaken: the page reloads, which holds both entries.
  vi.mocked(api.getAccountSettings).mockResolvedValue(base({ allowed_recipients: [
    { id: 1, account_id: 7, entry: 'a@y.at', created_at: 1 },
    { id: 2, account_id: 7, entry: 'b@y.at', created_at: 2 },
  ] }));
  first(base({ allowed_recipients: [{ id: 1, account_id: 7, entry: 'a@y.at', created_at: 1 }] }));
  await settle();
  expect(root.querySelectorAll('li.recipient')).toHaveLength(2);
});

test('an overtaken successful save reloads the settings', async () => {
  const { root } = await open();
  let smtpDone!: (s: AccountSettings) => void;
  vi.mocked(api.saveSmtp).mockImplementationOnce(() => new Promise((r) => { smtpDone = r; }));
  const saved = { host: 'smtp.neu.at', port: 587, security: 'starttls' as const };
  // The name answers first, with a snapshot taken before the SMTP save wrote.
  vi.mocked(api.setDisplayName).mockResolvedValueOnce(base({ display_name: 'Neu' }));
  byLabel<HTMLInputElement>(root, 'SMTP-Server').value = 'smtp.neu.at';
  byLabel<HTMLInputElement>(root, 'Port').value = '587';
  byLabel<HTMLSelectElement>(root, 'Verschlüsselung').value = 'starttls';
  btn(root, 'Speichern und testen').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  byLabel<HTMLInputElement>(root, 'Anzeigename').value = 'Neu';
  byLabel(root, 'Anzeigename').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  vi.mocked(api.getAccountSettings).mockResolvedValue(base({ display_name: 'Neu', smtp: saved }));
  smtpDone(base({ smtp: saved }));
  await settle();
  expect(byLabel<HTMLInputElement>(root, 'SMTP-Server').value).toBe('smtp.neu.at');
  expect(byLabel<HTMLInputElement>(root, 'Port').value).toBe('587');
  expect(byLabel<HTMLInputElement>(root, 'Anzeigename').value).toBe('Neu');
  expect(root.querySelector<HTMLElement>('.success[role="status"]')!.hidden).toBe(false);
});

test('a reload answer does not replace the answer of a call started after it', async () => {
  const { root } = await open();
  let smtpDone!: (s: AccountSettings) => void;
  let reloaded!: (s: AccountSettings) => void;
  vi.mocked(api.saveSmtp).mockImplementationOnce(() => new Promise((r) => { smtpDone = r; }));
  vi.mocked(api.setDisplayName)
    .mockResolvedValueOnce(base({ display_name: 'Neu' }))
    .mockResolvedValueOnce(base({ display_name: 'Neuer' }));
  btn(root, 'Speichern und testen').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  byLabel<HTMLInputElement>(root, 'Anzeigename').value = 'Neu';
  byLabel(root, 'Anzeigename').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  vi.mocked(api.getAccountSettings).mockImplementationOnce(() => new Promise((r) => { reloaded = r; }));
  smtpDone(base());
  await settle();
  // A save started after the reload answers first and stays shown.
  byLabel(root, 'Anzeigename').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  reloaded(base({ display_name: 'Neu' }));
  await settle();
  expect(byLabel<HTMLInputElement>(root, 'Anzeigename').value).toBe('Neuer');
});

test('a failing reload keeps what the page shows', async () => {
  const { root } = await open();
  let smtpDone!: (s: AccountSettings) => void;
  vi.mocked(api.saveSmtp).mockImplementationOnce(() => new Promise((r) => { smtpDone = r; }));
  vi.mocked(api.setDisplayName).mockResolvedValueOnce(base({ display_name: 'Neu' }));
  btn(root, 'Speichern und testen').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  byLabel<HTMLInputElement>(root, 'Anzeigename').value = 'Neu';
  byLabel(root, 'Anzeigename').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  vi.mocked(api.getAccountSettings).mockRejectedValueOnce('Datenbankfehler.');
  smtpDone(base());
  await settle();
  expect(byLabel<HTMLInputElement>(root, 'Anzeigename').value).toBe('Neu');
  expect(alerts(root)).toEqual([]);
  expect(btn(root, 'Speichern und testen').disabled).toBe(false);
});

test('an overtaken save does nothing after the view was disposed', async () => {
  const { root, dispose } = await open();
  let smtpDone!: (s: AccountSettings) => void;
  vi.mocked(api.saveSmtp).mockImplementationOnce(() => new Promise((r) => { smtpDone = r; }));
  vi.mocked(api.setDisplayName).mockResolvedValueOnce(base({ display_name: 'Neu' }));
  btn(root, 'Speichern und testen').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  byLabel(root, 'Anzeigename').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  dispose();
  vi.mocked(api.getAccountSettings).mockClear();
  smtpDone(base());
  await settle();
  expect(api.getAccountSettings).not.toHaveBeenCalled();
  expect(root.childElementCount).toBe(0);
});

test('an error in one section is shown although another section saved meanwhile', async () => {
  const { root } = await open();
  let fail!: (e: unknown) => void;
  vi.mocked(api.setDisplayName).mockImplementationOnce(() => new Promise((_, rej) => { fail = rej; }));
  vi.mocked(api.setProcessedKeyword).mockResolvedValueOnce(base({ processed_keyword: true }));
  byLabel(root, 'Anzeigename').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  const box = root.querySelector<HTMLInputElement>('#set-processed-keyword')!;
  box.checked = true;
  box.dispatchEvent(new Event('change', { bubbles: true }));
  await settle();
  fail('Der Anzeigename ist zu lang.');
  await settle();
  expect(alerts(root)).toEqual(['Der Anzeigename ist zu lang.']);
});

test('an error overtaken by a newer call of the same section stays hidden', async () => {
  const { root } = await open();
  let fail!: (e: unknown) => void;
  vi.mocked(api.addAllowedRecipient)
    .mockImplementationOnce(() => new Promise((_, rej) => { fail = rej; }))
    .mockResolvedValueOnce(base({ allowed_recipients: [
      { id: 1, account_id: 7, entry: 'a@y.at', created_at: 1 },
      { id: 2, account_id: 7, entry: 'b@y.at', created_at: 2 },
    ] }));
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'a@y.at';
  submitRecipient(root);
  confirmRecipient(root);
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'b@y.at';
  submitRecipient(root);
  confirmRecipient(root);
  await settle();
  expect(root.querySelectorAll('li.recipient')).toHaveLength(2);
  fail('Ungültige Adresse.');
  await settle();
  expect(alerts(root)).toEqual([]);
  expect(root.querySelectorAll('li.recipient')).toHaveLength(2);
});

const rcptSection = (root: HTMLElement) => root.querySelector<HTMLElement>('section[aria-labelledby="set-rcpt-title"]')!;

test('a refused add is shown although a confirmation was opened and cancelled meanwhile', async () => {
  const { root } = await open();
  let fail!: (e: unknown) => void;
  vi.mocked(api.addAllowedRecipient).mockImplementationOnce(() => new Promise((_, rej) => { fail = rej; }));
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'a@y.at';
  submitRecipient(root);
  confirmRecipient(root);
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'b@y.at';
  submitRecipient(root);
  [...rcptConfirm(root)!.querySelectorAll('button')].find((b) => b.textContent === 'Abbrechen')!.click();
  expect(rcptConfirm(root)).toBeNull();
  fail('Ungültige Adresse.');
  await settle();
  expect(alerts(rcptSection(root))).toEqual(['Ungültige Adresse.']);
  expect(api.addAllowedRecipient).toHaveBeenCalledTimes(1);
});

test('an older success of a section leaves the error of its newer failed call visible', async () => {
  const { root } = await open();
  let first!: (s: AccountSettings) => void;
  vi.mocked(api.addAllowedRecipient)
    .mockImplementationOnce(() => new Promise((r) => { first = r; }))
    .mockRejectedValueOnce('Ungültige Adresse.');
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'a@y.at';
  submitRecipient(root);
  confirmRecipient(root);
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'b@y';
  submitRecipient(root);
  confirmRecipient(root);
  await settle();
  expect(alerts(rcptSection(root))).toEqual(['Ungültige Adresse.']);
  first(base({ allowed_recipients: [{ id: 1, account_id: 7, entry: 'a@y.at', created_at: 1 }] }));
  await settle();
  expect(root.querySelectorAll('li.recipient')).toHaveLength(1);
  expect(alerts(rcptSection(root))).toEqual(['Ungültige Adresse.']);
});

test('a half-typed recipient survives Als Standard on a signature', async () => {
  const { root } = await open(base({ signatures: [sig(1, 'A', { is_default: true }), sig(2, 'B')] }));
  byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value = 'halb@';
  vi.mocked(api.setDefaultSignature).mockResolvedValue(
    base({ signatures: [sig(1, 'A'), sig(2, 'B', { is_default: true })] }),
  );
  btn(root, 'Signatur B als Standard').click();
  await settle();
  expect(byLabel<HTMLInputElement>(root, 'Adresse oder Domain').value).toBe('halb@');
});

test('an open signature form keeps its draft when another signature becomes default', async () => {
  const { root } = await open(base({ signatures: [sig(1, 'A', { is_default: true }), sig(2, 'B')] }));
  btn(root, 'Signatur hinzufügen').click();
  byLabel<HTMLInputElement>(root, 'Name').value = 'Neu halb';
  vi.mocked(api.setDefaultSignature).mockResolvedValue(
    base({ signatures: [sig(1, 'A'), sig(2, 'B', { is_default: true })] }),
  );
  btn(root, 'Signatur B als Standard').click();
  await settle();
  expect(byLabel<HTMLInputElement>(root, 'Name').value).toBe('Neu halb');
});

const options = (select: HTMLSelectElement) => [...select.options].map((o) => [o.value, o.textContent]);

const pick = (select: HTMLSelectElement, value: string) => {
  select.value = value;
  select.dispatchEvent(new Event('change', { bubbles: true }));
};

const withRole = (role: 'trash' | 'archive' | 'drafts' | 'sent', folderId: number | null, path: string | null,
  source: 'override' | 'server' | 'name' | 'none') =>
  base({
    folder_roles: base().folder_roles.map((r) => (r.role === role
      ? { role, folder_id: folderId, folder_path: path, source } : r)),
  });

test('folders: detected folder or hint per role; the account folders to choose from', async () => {
  const { root } = await open();
  const trash = byLabel<HTMLSelectElement>(root, 'Papierkorb');
  const archive = byLabel<HTMLSelectElement>(root, 'Archiv');
  expect(byLabel<HTMLSelectElement>(root, 'Entwürfe').value).toBe('');
  expect(byLabel<HTMLSelectElement>(root, 'Gesendet').value).toBe('');
  // Automatic detection is the choice unless the user picked a folder.
  expect(trash.value).toBe('');
  expect(archive.value).toBe('');
  expect(options(archive)).toEqual([
    ['', 'Automatisch erkennen'], ['11', 'INBOX.Archives'], ['12', 'INBOX.Archiv'],
    ['13', 'INBOX.Drafts'], ['14', 'INBOX.Sent'],
  ]);
  // The trash folder is offered only for the trash.
  expect(options(trash).map((o) => o[1])).toContain('Trash');
  const text = root.querySelector('.folder-roles')!.textContent!;
  expect(text).toContain('Kein Ordner gefunden, bitte auswählen');
  expect(text).toContain('Erkannt: INBOX.Archiv');
  expect(text).toContain('Erkannt: INBOX.Sent');
});

test('folders: the spam folder is a fifth role; a junk folder is offered only there', async () => {
  const { root } = await open(base({
    folder_roles: [
      ...base().folder_roles,
      { role: 'junk', folder_id: 16, folder_path: 'INBOX.Spam', source: 'server' },
    ],
    folders: [...base().folders, { id: 16, path: 'INBOX.Spam', role: 'junk' }],
  }));
  const junk = byLabel<HTMLSelectElement>(root, 'Spam');
  expect(options(junk).map((o) => o[1])).toContain('INBOX.Spam');
  expect(options(junk).map((o) => o[1])).not.toContain('Trash');
  expect(options(byLabel<HTMLSelectElement>(root, 'Archiv')).map((o) => o[1])).not.toContain('INBOX.Spam');
  expect(options(byLabel<HTMLSelectElement>(root, 'Papierkorb')).map((o) => o[1])).not.toContain('INBOX.Spam');
  expect(root.querySelector('.folder-roles')!.textContent).toContain('Erkannt: INBOX.Spam');
  vi.mocked(api.setFolderRole).mockResolvedValue(base());
  pick(junk, '16');
  await settle();
  expect(api.setFolderRole).toHaveBeenCalledWith(7, 'junk', 16);
});

test('folders: a choice saves at once; Automatisch erkennen clears it', async () => {
  const { root } = await open();
  vi.mocked(api.setFolderRole).mockResolvedValue(withRole('trash', 11, 'INBOX.Archives', 'override'));
  pick(byLabel<HTMLSelectElement>(root, 'Papierkorb'), '11');
  await settle();
  expect(api.setFolderRole).toHaveBeenCalledWith(7, 'trash', 11);
  expect(byLabel<HTMLSelectElement>(root, 'Papierkorb').value).toBe('11');
  expect(root.querySelector('.folder-roles')!.textContent).not.toContain('Kein Ordner gefunden');

  vi.mocked(api.setFolderRole).mockResolvedValue(base());
  pick(byLabel<HTMLSelectElement>(root, 'Papierkorb'), '');
  await settle();
  expect(api.setFolderRole).toHaveBeenLastCalledWith(7, 'trash', null);
  expect(byLabel<HTMLSelectElement>(root, 'Papierkorb').value).toBe('');
  expect(root.querySelector('.folder-roles')!.textContent).toContain('Kein Ordner gefunden, bitte auswählen');
});

test('folders: a refused choice shows the error and the saved choice again', async () => {
  const { root } = await open();
  vi.mocked(api.setFolderRole).mockRejectedValue('Ordner nicht gefunden.');
  pick(byLabel<HTMLSelectElement>(root, 'Archiv'), '11');
  await settle();
  expect(alerts(root)).toEqual(['Ordner nicht gefunden.']);
  expect(byLabel<HTMLSelectElement>(root, 'Archiv').value).toBe('');
});

test('folders: an older answer does not undo a newer choice', async () => {
  const { root } = await open();
  let first!: (s: AccountSettings) => void;
  vi.mocked(api.setFolderRole)
    .mockImplementationOnce(() => new Promise((r) => { first = r; }))
    .mockResolvedValueOnce(withRole('archive', 11, 'INBOX.Archives', 'override'));
  pick(byLabel<HTMLSelectElement>(root, 'Archiv'), '13');
  pick(byLabel<HTMLSelectElement>(root, 'Archiv'), '11');
  await settle();
  expect(byLabel<HTMLSelectElement>(root, 'Archiv').value).toBe('11');
  // The older answer is overtaken: the page reloads, which holds the newer choice.
  vi.mocked(api.getAccountSettings).mockResolvedValue(withRole('archive', 11, 'INBOX.Archives', 'override'));
  first(withRole('archive', 13, 'INBOX.Drafts', 'override'));
  await settle();
  expect(byLabel<HTMLSelectElement>(root, 'Archiv').value).toBe('11');
});

test('folders: an older success after a newer failure is shown', async () => {
  const { root } = await open();
  let first!: (s: AccountSettings) => void;
  vi.mocked(api.setFolderRole)
    .mockImplementationOnce(() => new Promise((r) => { first = r; }))
    .mockRejectedValueOnce('Ordner nicht gefunden.');
  pick(byLabel<HTMLSelectElement>(root, 'Archiv'), '13');
  pick(byLabel<HTMLSelectElement>(root, 'Archiv'), '11');
  await settle();
  expect(alerts(root)).toEqual(['Ordner nicht gefunden.']);
  // The first choice was saved on the server: the app shows it.
  first(withRole('archive', 13, 'INBOX.Drafts', 'override'));
  await settle();
  expect(byLabel<HTMLSelectElement>(root, 'Archiv').value).toBe('13');
});

const cand = (id: string, over: Partial<SignatureCandidate> = {}): SignatureCandidate => ({
  id, source: 'thunderbird', name: id, address: null, text_preview: `Vorschau ${id}`,
  has_html: true, image_count: 0, skipped_images: [], ...over,
});

test('SMTP: success message after a tested save, gone on the next edit', async () => {
  const { root } = await open();
  vi.mocked(api.saveSmtp).mockResolvedValue(base());
  btn(root, 'Speichern und testen').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  const ok = root.querySelector<HTMLElement>('.success[role="status"]')!;
  expect(ok.textContent).toBe('Verbindung erfolgreich geprüft und gespeichert.');
  expect(ok.hidden).toBe(false);
  expect(btn(root, 'Speichern und testen').disabled).toBe(false);
  byLabel<HTMLInputElement>(root, 'SMTP-Server').dispatchEvent(new Event('input', { bubbles: true }));
  expect(root.querySelector<HTMLElement>('.success')!.hidden).toBe(true);
});

test('SMTP: no success message after a failed test', async () => {
  const { root } = await open();
  vi.mocked(api.saveSmtp).mockRejectedValue('Postausgang nicht erreichbar.');
  btn(root, 'Speichern und testen').closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(root.querySelector<HTMLElement>('.success')!.hidden).toBe(true);
});

test('import: candidates are listed with the account match first, then imported', async () => {
  const { root } = await open(base(), 'a@firma.at');
  vi.mocked(api.listSignatureCandidates).mockResolvedValue([
    cand('tb:1', { name: 'Privat', address: 'x@privat.at', source: 'outlook' }),
    cand('tb:2', {
      name: 'Büro', address: 'A@Firma.at', image_count: 2, skipped_images: [{ file: 'logo.bmp', reason: { code: 'skip_unsupported_type' } }],
    }),
  ]);
  btn(root, 'Aus Thunderbird oder Outlook übernehmen').click();
  await settle();
  const items = [...root.querySelectorAll('li.candidate')];
  expect(items.map((i) => i.querySelector('strong')!.textContent)).toEqual(['Büro', 'Privat']);
  expect(items[0]!.querySelector('.badge')!.textContent).toBe('passt zu diesem Konto');
  expect(items[1]!.querySelector('.badge')).toBeNull();
  expect(items[0]!.textContent).toContain('Thunderbird');
  expect(items[1]!.textContent).toContain('Outlook');
  expect(items[0]!.textContent).toContain('enthält 2 Bilder');
  expect(items[0]!.textContent).toContain('Nicht übernommen: logo.bmp: nur PNG, JPEG und GIF werden unterstützt');
  expect(items[1]!.textContent).not.toContain('Nicht übernommen');

  vi.mocked(api.importSignature).mockResolvedValue(base({ signatures: [sig(3, 'Büro', { image_count: 2, is_default: true })] }));
  (items[0]!.querySelector('button.primary') as HTMLButtonElement).click();
  await settle();
  expect(api.importSignature).toHaveBeenCalledWith(7, 'tb:2', null);
  expect(root.querySelector('li.candidate')).toBeNull();
  expect(root.querySelector('li.sig')!.textContent).toContain('2 Bilder');
});

test('import: empty state names the new Outlook; errors show', async () => {
  const { root } = await open();
  vi.mocked(api.listSignatureCandidates).mockResolvedValue([]);
  btn(root, 'Aus Thunderbird oder Outlook übernehmen').click();
  await settle();
  expect(root.textContent).toContain(
    'Keine Signaturen gefunden. Signaturen aus dem neuen Outlook liegen in der Cloud und lassen sich hier nicht übernehmen.',
  );
  btn(root, 'Schließen').click();
  vi.mocked(api.listSignatureCandidates).mockRejectedValue('Datenbankfehler.');
  btn(root, 'Aus Thunderbird oder Outlook übernehmen').click();
  await settle();
  expect(alerts(root)).toEqual(['Datenbankfehler.']);
  expect(btn(root, 'Aus Thunderbird oder Outlook übernehmen').disabled).toBe(false);
});

test('import: a refused import keeps the list and shows the error', async () => {
  const { root } = await open();
  vi.mocked(api.listSignatureCandidates).mockResolvedValue([cand('tb:1', { name: 'Büro' })]);
  btn(root, 'Aus Thunderbird oder Outlook übernehmen').click();
  await settle();
  vi.mocked(api.importSignature).mockRejectedValue('Diese Signatur wurde nicht mehr gefunden.');
  btn(root, 'Übernehmen').click();
  await settle();
  expect(alerts(root)).toEqual(['Diese Signatur wurde nicht mehr gefunden.']);
  expect(root.querySelectorAll('li.candidate')).toHaveLength(1);
  expect(btn(root, 'Übernehmen').disabled).toBe(false);
});

test('signature rows show the image count only when there are images', async () => {
  const { root } = await open(base({ signatures: [sig(1, 'A', { image_count: 1 }), sig(2, 'B')] }));
  const items = [...root.querySelectorAll('li.sig')];
  expect(items[0]!.textContent).toContain('1 Bild');
  expect(items[1]!.textContent).not.toContain('Bild');
});

test('markup in candidate texts stays text', async () => {
  const { root } = await open();
  vi.mocked(api.listSignatureCandidates).mockResolvedValue([
    cand('tb:1', { name: '<i>x</i>', text_preview: '<img src=x onerror=alert(1)>' }),
  ]);
  btn(root, 'Aus Thunderbird oder Outlook übernehmen').click();
  await settle();
  expect(root.querySelector('li.candidate i')).toBeNull();
  expect(root.querySelector('li.candidate img')).toBeNull();
  expect(root.querySelector('li.candidate')!.textContent).not.toContain('onerror');
});

const attSection = (root: HTMLElement) => root.querySelector<HTMLElement>('section[aria-labelledby="set-att-title"]')!;
const LIMIT = 'Größengrenze für die Textsuche (MB)';
const DIR = 'Speicherort für gespeicherte Anhänge';
const DEFAULT_DIR = 'C:\\Users\\x\\Downloads\\Mailbrain';
const submit = (root: HTMLElement, form: number) =>
  attSection(root).querySelectorAll('form')[form]!.dispatchEvent(new Event('submit', { cancelable: true }));

test('attachment section shows the loaded values', async () => {
  const { root } = await openPage('attachments');
  const sec = attSection(root);
  expect(sec.querySelector('h2')!.textContent).toBe('Anhänge');
  expect(byLabel<HTMLInputElement>(root, LIMIT).value).toBe('25');
  expect(sec.textContent).toContain('Größere Anhänge bleiben über den Dateinamen auffindbar und lassen sich trotzdem speichern.');
  const dir = byLabel<HTMLInputElement>(root, DIR);
  expect(dir.value).toBe('');
  expect(dir.placeholder).toBe(DEFAULT_DIR);
  expect(sec.textContent).toContain('Anhang-Cache: 30,0 MB von 500,0 MB');
});

test('the attachment section appears even without an account', async () => {
  vi.mocked(api.getStatus).mockResolvedValue([]);
  const { root } = await openPage('attachments');
  expect(attSection(root)).not.toBeNull();
});

test('saving the size limit calls the command and shows the answer', async () => {
  const { root } = await openPage('attachments');
  vi.mocked(api.setAttachmentMaxMb).mockResolvedValue(att({ max_mb: 50 }));
  byLabel<HTMLInputElement>(root, LIMIT).value = '50';
  submit(root, 0);
  await settle();
  expect(api.setAttachmentMaxMb).toHaveBeenCalledWith(50);
  expect(byLabel<HTMLInputElement>(root, LIMIT).value).toBe('50');
});

test('a refused size limit shows the backend error and keeps the input', async () => {
  const { root } = await openPage('attachments');
  vi.mocked(api.setAttachmentMaxMb).mockRejectedValue('Bitte ein Limit von 1 bis 200 MB wählen.');
  byLabel<HTMLInputElement>(root, LIMIT).value = '999';
  submit(root, 0);
  await settle();
  expect(alerts(attSection(root))).toEqual(['Bitte ein Limit von 1 bis 200 MB wählen.']);
  expect(byLabel<HTMLInputElement>(root, LIMIT).value).toBe('999');
});

test('a non-numeric size limit is refused without a call', async () => {
  const { root } = await openPage('attachments');
  byLabel<HTMLInputElement>(root, LIMIT).value = 'abc';
  submit(root, 0);
  await settle();
  expect(api.setAttachmentMaxMb).not.toHaveBeenCalled();
  expect(alerts(attSection(root))).toEqual(['Bitte ein Limit von 1 bis 200 MB wählen.']);
});

test('saving the folder and going back to the default', async () => {
  const { root } = await openPage('attachments');
  vi.mocked(api.setAttachmentSaveDir).mockResolvedValue(att({ save_dir: 'D:\Anhänge' }));
  byLabel<HTMLInputElement>(root, DIR).value = ' D:\Anhänge ';
  submit(root, 1);
  await settle();
  expect(api.setAttachmentSaveDir).toHaveBeenCalledWith('D:\Anhänge');
  expect(byLabel<HTMLInputElement>(root, DIR).value).toBe('D:\Anhänge');

  vi.mocked(api.setAttachmentSaveDir).mockResolvedValue(att());
  btn(root, 'Standard verwenden').click();
  await settle();
  expect(api.setAttachmentSaveDir).toHaveBeenLastCalledWith(null);
  expect(byLabel<HTMLInputElement>(root, DIR).value).toBe('');
});

test('a refused folder shows the backend error', async () => {
  const { root } = await openPage('attachments');
  const msg = 'Bitte einen vollständigen Pfad angeben, z. B. C:\Users\…\Downloads\Mailbrain.';
  vi.mocked(api.setAttachmentSaveDir).mockRejectedValue(msg);
  byLabel<HTMLInputElement>(root, DIR).value = 'rel';
  submit(root, 1);
  await settle();
  expect(alerts(attSection(root))).toEqual([msg]);
});

test('clearing the cache needs a confirmation', async () => {
  const { root } = await openPage('attachments');
  btn(root, 'Cache leeren').click();
  expect(api.clearAttachmentCache).not.toHaveBeenCalled();
  expect(attSection(root).textContent).toContain('Wirklich leeren?');
  btn(attSection(root), 'Abbrechen').click();
  expect(attSection(root).textContent).not.toContain('Wirklich leeren?');
  expect(api.clearAttachmentCache).not.toHaveBeenCalled();

  btn(root, 'Cache leeren').click();
  vi.mocked(api.clearAttachmentCache).mockResolvedValue(att({ cache_bytes: 0 }));
  btn(attSection(root), 'Leeren').click();
  await settle();
  expect(api.clearAttachmentCache).toHaveBeenCalledTimes(1);
  expect(attSection(root).textContent).toContain('Anhang-Cache: 0,0 MB von 500,0 MB');
  expect(attSection(root).textContent).not.toContain('Wirklich leeren?');
});

test('a failed cache clear shows the error', async () => {
  const { root } = await openPage('attachments');
  vi.mocked(api.clearAttachmentCache).mockRejectedValue('Der Zwischenspeicher konnte nicht geleert werden.');
  btn(root, 'Cache leeren').click();
  btn(attSection(root), 'Leeren').click();
  await settle();
  expect(alerts(attSection(root))).toEqual(['Der Zwischenspeicher konnte nicht geleert werden.']);
});

test('a refused size limit is shown although the folder was saved meanwhile', async () => {
  const { root } = await openPage('attachments');
  let fail!: (e: unknown) => void;
  vi.mocked(api.setAttachmentMaxMb).mockImplementationOnce(() => new Promise((_, rej) => { fail = rej; }));
  vi.mocked(api.setAttachmentSaveDir).mockResolvedValueOnce(att({ save_dir: 'D:\\Anhänge' }));
  byLabel<HTMLInputElement>(root, LIMIT).value = '50';
  submit(root, 0);
  byLabel<HTMLInputElement>(root, DIR).value = 'D:\\Anhänge';
  submit(root, 1);
  await settle();
  fail('Bitte ein Limit von 1 bis 200 MB wählen.');
  await settle();
  expect(alerts(attSection(root))).toEqual(['Bitte ein Limit von 1 bis 200 MB wählen.']);
  expect(byLabel<HTMLInputElement>(root, LIMIT).value).toBe('50');
});

test('an overtaken cache clear reloads the attachment settings', async () => {
  const { root } = await openPage('attachments');
  let cleared!: (a: AttachmentSettings) => void;
  vi.mocked(api.clearAttachmentCache).mockImplementationOnce(() => new Promise((r) => { cleared = r; }));
  // The folder save answers first, with the cache size from before the clear.
  vi.mocked(api.setAttachmentSaveDir).mockResolvedValueOnce(att({ save_dir: 'D:\\Anhänge' }));
  btn(root, 'Cache leeren').click();
  btn(attSection(root), 'Leeren').click();
  byLabel<HTMLInputElement>(root, DIR).value = 'D:\\Anhänge';
  submit(root, 1);
  await settle();
  expect(attSection(root).textContent).toContain('Anhang-Cache: 30,0 MB von 500,0 MB');
  vi.mocked(api.getAttachmentSettings).mockResolvedValue(att({ save_dir: 'D:\\Anhänge', cache_bytes: 0 }));
  cleared(att({ cache_bytes: 0 }));
  await settle();
  expect(attSection(root).textContent).toContain('Anhang-Cache: 0,0 MB von 500,0 MB');
  expect(byLabel<HTMLInputElement>(root, DIR).value).toBe('D:\\Anhänge');
});

test('a load error of the attachment settings is shown', async () => {
  vi.mocked(api.getAttachmentSettings).mockRejectedValue('Datenbankfehler.');
  const { root } = await openPage('attachments');
  expect(alerts(root)).toContain('Datenbankfehler.');
});

const insSection = (root: HTMLElement) => root.querySelector<HTMLElement>('section[aria-labelledby="set-ins-title"]')!;
const accInsSection = (root: HTMLElement) => root.querySelector<HTMLElement>('section[aria-labelledby="set-acc-ins-title"]')!;
const kwSection = (root: HTMLElement) => root.querySelector<HTMLElement>('section[aria-labelledby="set-kw-title"]')!;
const GENERAL = 'Allgemeine Anweisungen für alle Konten';
const ACCOUNT = 'Zusätzliche Anweisungen für dieses Konto';
const KEYWORD = 'Bearbeitet-Markierung auch am Mailserver setzen (Schlagwort $Bearbeitet)';
const submitForm = (sec: HTMLElement) => sec.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
const typeInto = (area: HTMLTextAreaElement, value: string) => {
  area.value = value;
  area.dispatchEvent(new Event('input', { bubbles: true }));
};

test('the general instructions section shows text, hint and counter', async () => {
  vi.mocked(api.getInstructionsSettings).mockResolvedValue({ general: 'Immer höflich.' });
  const { root } = await openPage('instructions');
  const sec = insSection(root);
  expect(byLabel<HTMLTextAreaElement>(root, GENERAL).value).toBe('Immer höflich.');
  expect(sec.textContent).toContain('14 von 20.000 Zeichen');
  expect(sec.textContent).toContain(
    'Jeder verbundene Agent liest diese Anweisungen über get_instructions. Beispiel: Fragen zu Rechnungen an buchhaltung@… weiterleiten (die Adresse muss unter „Erlaubte Empfänger“ stehen).',
  );
});

test('typing during an in-flight save of the general instructions is kept', async () => {
  const { root } = await openPage('instructions');
  let resolve!: (i: InstructionsSettings) => void;
  vi.mocked(api.setGeneralInstructions).mockImplementation(() => new Promise((r) => { resolve = r; }));
  typeInto(byLabel<HTMLTextAreaElement>(root, GENERAL), 'Erster Teil');
  submitForm(insSection(root));
  typeInto(byLabel<HTMLTextAreaElement>(root, GENERAL), 'Erster Teil und mehr');
  resolve({ general: 'Erster Teil' });
  await settle();
  expect(byLabel<HTMLTextAreaElement>(root, GENERAL).value).toBe('Erster Teil und mehr');
  expect(insSection(root).textContent).toContain('20 von 20.000 Zeichen');
});

test('the counter follows the typing, with a thousands separator', async () => {
  const { root } = await openBoth(base());
  expect(insSection(root).textContent).toContain('0 von 20.000 Zeichen');
  typeInto(byLabel<HTMLTextAreaElement>(root, GENERAL), 'x'.repeat(1234));
  expect(insSection(root).textContent).toContain('1.234 von 20.000 Zeichen');
  typeInto(byLabel<HTMLTextAreaElement>(root, ACCOUNT), 'äö');
  expect(accInsSection(root).textContent).toContain('2 von 20.000 Zeichen');
});

test('saving the general instructions sends the trimmed text and shows the answer', async () => {
  const { root } = await openPage('instructions');
  vi.mocked(api.setGeneralInstructions).mockResolvedValue({ general: 'Rechnungen weiterleiten' });
  typeInto(byLabel<HTMLTextAreaElement>(root, GENERAL), '  Rechnungen weiterleiten \n');
  submitForm(insSection(root));
  await settle();
  expect(api.setGeneralInstructions).toHaveBeenCalledWith('Rechnungen weiterleiten');
  expect(byLabel<HTMLTextAreaElement>(root, GENERAL).value).toBe('Rechnungen weiterleiten');
  expect(alerts(insSection(root))).toEqual([]);
});

test('blank general instructions are sent as null', async () => {
  const { root } = await openPage('instructions');
  vi.mocked(api.setGeneralInstructions).mockResolvedValue({ general: null });
  typeInto(byLabel<HTMLTextAreaElement>(root, GENERAL), '  \n ');
  submitForm(insSection(root));
  await settle();
  expect(api.setGeneralInstructions).toHaveBeenCalledWith(null);
  expect(byLabel<HTMLTextAreaElement>(root, GENERAL).value).toBe('');
});

test('a refused general text shows the backend error and keeps the input', async () => {
  const { root } = await openPage('instructions');
  const msg = 'Der Text ist zu lang (höchstens 20.000 Zeichen).';
  vi.mocked(api.setGeneralInstructions).mockRejectedValue(msg);
  typeInto(byLabel<HTMLTextAreaElement>(root, GENERAL), 'zu lang');
  submitForm(insSection(root));
  await settle();
  expect(alerts(insSection(root))).toEqual([msg]);
  expect(byLabel<HTMLTextAreaElement>(root, GENERAL).value).toBe('zu lang');
});

test('an overtaken error of the general instructions stays hidden', async () => {
  const { root } = await openPage('instructions');
  let fail!: (e: unknown) => void;
  vi.mocked(api.setGeneralInstructions)
    .mockImplementationOnce(() => new Promise((_, rej) => { fail = rej; }))
    .mockResolvedValueOnce({ general: 'Erster Teil und mehr' });
  typeInto(byLabel<HTMLTextAreaElement>(root, GENERAL), 'Erster Teil');
  submitForm(insSection(root));
  typeInto(byLabel<HTMLTextAreaElement>(root, GENERAL), 'Erster Teil und mehr');
  submitForm(insSection(root));
  await settle();
  fail('Der Text ist zu lang (höchstens 20.000 Zeichen).');
  await settle();
  expect(alerts(insSection(root))).toEqual([]);
  expect(byLabel<HTMLTextAreaElement>(root, GENERAL).value).toBe('Erster Teil und mehr');
});

test('a load error of the general instructions is shown', async () => {
  vi.mocked(api.getInstructionsSettings).mockRejectedValue('Datenbankfehler.');
  const { root } = await openPage('instructions');
  expect(alerts(root)).toContain('Datenbankfehler.');
});

test('mail-like text in instructions stays text', async () => {
  const evil = '<img src=x onerror=alert(1)><b>fett</b>';
  vi.mocked(api.getInstructionsSettings).mockResolvedValue({ general: evil });
  const { root } = await openBoth(base({ instructions: evil }));
  expect(insSection(root).querySelector('img, b')).toBeNull();
  expect(accInsSection(root).querySelector('img, b')).toBeNull();
  expect(byLabel<HTMLTextAreaElement>(root, GENERAL).value).toBe(evil);
  expect(byLabel<HTMLTextAreaElement>(root, ACCOUNT).value).toBe(evil);
});

test('saving the account instructions: trimmed text, blank as null, the answer is shown', async () => {
  const { root } = await open();
  vi.mocked(api.setAccountInstructions).mockResolvedValue(base({ instructions: 'Nur Rechnungen' }));
  typeInto(byLabel<HTMLTextAreaElement>(root, ACCOUNT), ' Nur Rechnungen\n');
  submitForm(accInsSection(root));
  await settle();
  expect(api.setAccountInstructions).toHaveBeenCalledWith(7, 'Nur Rechnungen');
  expect(byLabel<HTMLTextAreaElement>(root, ACCOUNT).value).toBe('Nur Rechnungen');

  vi.mocked(api.setAccountInstructions).mockResolvedValue(base());
  typeInto(byLabel<HTMLTextAreaElement>(root, ACCOUNT), '   ');
  submitForm(accInsSection(root));
  await settle();
  expect(api.setAccountInstructions).toHaveBeenLastCalledWith(7, null);
  expect(byLabel<HTMLTextAreaElement>(root, ACCOUNT).value).toBe('');
});

test('a refused account text shows the backend error', async () => {
  const { root } = await open();
  const msg = 'Der Text ist zu lang (höchstens 20.000 Zeichen).';
  vi.mocked(api.setAccountInstructions).mockRejectedValue(msg);
  typeInto(byLabel<HTMLTextAreaElement>(root, ACCOUNT), 'x');
  submitForm(accInsSection(root));
  await settle();
  expect(alerts(accInsSection(root))).toEqual([msg]);
  expect(byLabel<HTMLTextAreaElement>(root, ACCOUNT).value).toBe('x');
});

test('the keyword checkbox shows the saved value, hint, and saves immediately', async () => {
  const { root } = await open();
  const checkbox = root.querySelector<HTMLInputElement>('#set-processed-keyword')!;
  expect(checkbox.checked).toBe(false);
  expect(kwSection(root).textContent).toContain(KEYWORD);
  expect(kwSection(root).textContent).toContain(
    'Damit sehen auch andere Mailprogramme, was ein Agent schon erledigt hat. Nicht jeder Server unterstützt Schlagwörter.',
  );
  vi.mocked(api.setProcessedKeyword).mockResolvedValue(base({ processed_keyword: true }));
  checkbox.checked = true;
  checkbox.dispatchEvent(new Event('change', { bubbles: true }));
  await settle();
  expect(api.setProcessedKeyword).toHaveBeenCalledWith(7, true);
  expect(root.querySelector<HTMLInputElement>('#set-processed-keyword')!.checked).toBe(true);
});

test('a refused keyword change goes back to the saved value and shows the error', async () => {
  const { root } = await open(base({ processed_keyword: true }));
  vi.mocked(api.setProcessedKeyword).mockRejectedValue('Konto nicht gefunden.');
  const checkbox = root.querySelector<HTMLInputElement>('#set-processed-keyword')!;
  checkbox.checked = false;
  checkbox.dispatchEvent(new Event('change', { bubbles: true }));
  await settle();
  expect(alerts(kwSection(root))).toEqual(['Konto nicht gefunden.']);
  expect(root.querySelector<HTMLInputElement>('#set-processed-keyword')!.checked).toBe(true);
});

test('a stale keyword answer does not override a newer one', async () => {
  const { root } = await open();
  let first!: (s: AccountSettings) => void;
  vi.mocked(api.setProcessedKeyword)
    .mockImplementationOnce(() => new Promise<AccountSettings>((r) => { first = r; }))
    .mockResolvedValueOnce(base({ processed_keyword: false }));
  const checkbox = root.querySelector<HTMLInputElement>('#set-processed-keyword')!;
  checkbox.checked = true;
  checkbox.dispatchEvent(new Event('change', { bubbles: true }));
  checkbox.checked = false;
  checkbox.dispatchEvent(new Event('change', { bubbles: true }));
  await settle();
  first(base({ processed_keyword: true }));
  await settle();
  expect(root.querySelector<HTMLInputElement>('#set-processed-keyword')!.checked).toBe(false);
});

const MARK_ALL = 'Bisherige Mails als bearbeitet markieren';
const MARK_ALL_CONFIRM = 'Alle bisherigen Mails dieses Kontos gelten danach für Agents als erledigt. Fortfahren?';

test('the mark-all button sits in the keyword section with its hint', async () => {
  const { root } = await open();
  expect(btn(kwSection(root), MARK_ALL)).toBeTruthy();
  expect(kwSection(root).textContent).toContain(
    'Sinnvoll vor dem ersten automatischen Durchlauf, damit Agents nicht den ganzen Posteingang abarbeiten.',
  );
  expect(kwSection(root).textContent).toContain('nur in Mailbrain');
  expect(kwSection(root).textContent).not.toContain(MARK_ALL_CONFIRM);
});

test('a refused keyword change is gone when mark-all is opened', async () => {
  const { root } = await open();
  vi.mocked(api.setProcessedKeyword).mockRejectedValue('Konto nicht gefunden.');
  const checkbox = root.querySelector<HTMLInputElement>('#set-processed-keyword')!;
  checkbox.checked = true;
  checkbox.dispatchEvent(new Event('change', { bubbles: true }));
  await settle();
  expect(alerts(kwSection(root))).toEqual(['Konto nicht gefunden.']);
  btn(kwSection(root), MARK_ALL).click();
  expect(alerts(kwSection(root))).toEqual([]);
});

test('mark-all asks first, then marks and reports the count', async () => {
  const { root } = await open();
  vi.mocked(api.markAllProcessed).mockResolvedValue(42);
  btn(kwSection(root), MARK_ALL).click();
  const box = kwSection(root).querySelector<HTMLElement>('.confirm')!;
  expect(box.textContent).toContain(MARK_ALL_CONFIRM);
  expect(api.markAllProcessed).not.toHaveBeenCalled();
  btn(box, 'Markieren').click();
  await settle();
  expect(api.markAllProcessed).toHaveBeenCalledWith(7);
  expect(kwSection(root).querySelector('.confirm')).toBeNull();
  expect(kwSection(root).textContent).toContain('42 Mails als bearbeitet markiert.');
  expect(btn(kwSection(root), MARK_ALL)).toBeTruthy();
});

test('mark-all reports one mail in the singular', async () => {
  const { root } = await open();
  vi.mocked(api.markAllProcessed).mockResolvedValue(1);
  btn(kwSection(root), MARK_ALL).click();
  btn(kwSection(root).querySelector<HTMLElement>('.confirm')!, 'Markieren').click();
  await settle();
  expect(kwSection(root).textContent).toContain('1 Mail als bearbeitet markiert.');
  expect(kwSection(root).textContent).not.toContain('1 Mails');
});

test('mark-all can be cancelled and shows a refusal', async () => {
  const { root } = await open();
  btn(kwSection(root), MARK_ALL).click();
  btn(kwSection(root), 'Abbrechen').click();
  expect(kwSection(root).querySelector('.confirm')).toBeNull();
  expect(api.markAllProcessed).not.toHaveBeenCalled();

  vi.mocked(api.markAllProcessed).mockRejectedValue('Konto nicht gefunden.');
  btn(kwSection(root), MARK_ALL).click();
  btn(kwSection(root), 'Markieren').click();
  await settle();
  expect(alerts(kwSection(root))).toEqual(['Konto nicht gefunden.']);
  expect(kwSection(root).querySelector('.confirm')).toBeNull();
});

test('settings.ts never uses innerHTML', async () => {
  for (const source of [
    (await import('./settings.ts?raw')).default,
    (await import('./settings/app.ts?raw')).default,
    (await import('./settings/page.ts?raw')).default,
  ]) expect(source).not.toMatch(/innerHTML/);
});

const agentKwSection = (root: HTMLElement) =>
  root.querySelector<HTMLElement>('section[aria-labelledby="set-agent-kw-title"]')!;
const agentKwInput = (root: HTMLElement) => root.querySelector<HTMLInputElement>('#set-agent-keyword')!;
const typeAgentKw = (root: HTMLElement, value: string) => {
  const input = agentKwInput(root);
  input.value = value;
  input.dispatchEvent(new Event('change', { bubbles: true }));
};
const AGENT_KW_INVALID =
  'Das Schlagwort darf nur die Buchstaben A bis Z, Ziffern und die Zeichen - _ $ enthalten und höchstens 64 Zeichen lang sein.';

test('the agent keyword field shows the saved value and the three hints', async () => {
  const { root } = await open(base({ agent_keyword: 'Agent' }));
  expect(agentKwInput(root).value).toBe('Agent');
  const text = agentKwSection(root).textContent;
  expect(text).toContain('Entwürfe von Agents liegen immer ungelesen im Entwurfsordner. Mit einem Schlagwort bekommen diese Entwürfe und die Kopie in Gesendet, wenn ein Agent sendet, zusätzlich dieses Schlagwort am Mailserver.');
  expect(text).toContain('Erlaubt sind die Buchstaben A bis Z, Ziffern und die Zeichen - _ $, höchstens 64 Zeichen, keine Leerzeichen und keine Umlaute.');
  expect(text).toContain('Thunderbird zeigt das Schlagwort farbig an, sobald du dort ein Schlagwort mit genau diesem Namen anlegst. Andere Mailprogramme zeigen Schlagwörter eventuell nicht an. Gesendete Mails bei Gmail bekommen keines.');
  expect(agentKwSection(root).parentElement!.contains(root.querySelector('#set-processed-keyword'))).toBe(true);
});

test('a valid agent keyword is trimmed and saved on change', async () => {
  const { root } = await open();
  vi.mocked(api.setAgentKeyword).mockResolvedValue(base({ agent_keyword: '$label1' }));
  typeAgentKw(root, '  $label1 ');
  await settle();
  expect(api.setAgentKeyword).toHaveBeenCalledWith(7, '$label1');
  expect(agentKwInput(root).value).toBe('$label1');
});

test('clearing the field saves no keyword', async () => {
  const { root } = await open(base({ agent_keyword: 'Agent' }));
  vi.mocked(api.setAgentKeyword).mockResolvedValue(base());
  typeAgentKw(root, '');
  await settle();
  expect(api.setAgentKeyword).toHaveBeenCalledWith(7, null);
});

test('an invalid agent keyword is refused without a call', async () => {
  const { root } = await open();
  for (const bad of ['Für mich', 'a b', '\\Seen', 'x'.repeat(65)]) {
    typeAgentKw(root, bad);
    await settle();
    expect(api.setAgentKeyword).not.toHaveBeenCalled();
    expect(alerts(agentKwSection(root))).toEqual([AGENT_KW_INVALID]);
    expect(agentKwInput(root).value).toBe(bad);
  }
  vi.mocked(api.setAgentKeyword).mockResolvedValue(base({ agent_keyword: 'Agent_2-x' }));
  typeAgentKw(root, 'Agent_2-x');
  await settle();
  expect(api.setAgentKeyword).toHaveBeenCalledWith(7, 'Agent_2-x');
  expect(alerts(agentKwSection(root))).toEqual([]);
});

test('typing the saved keyword again clears an earlier validation error', async () => {
  const { root } = await open(base({ agent_keyword: 'Agent' }));
  typeAgentKw(root, 'a b');
  await settle();
  expect(alerts(agentKwSection(root))).toEqual([AGENT_KW_INVALID]);
  typeAgentKw(root, 'Agent');
  await settle();
  expect(alerts(agentKwSection(root))).toEqual([]);
  expect(api.setAgentKeyword).not.toHaveBeenCalled();
});

test('the agent keyword field does not cut off long input silently', async () => {
  const { root } = await open();
  expect(agentKwInput(root).hasAttribute('maxlength')).toBe(false);
});

test('an unchanged agent keyword saves nothing', async () => {
  const { root } = await open(base({ agent_keyword: 'Agent' }));
  typeAgentKw(root, ' Agent ');
  await settle();
  expect(api.setAgentKeyword).not.toHaveBeenCalled();
});

test('a refused agent keyword shows the backend error', async () => {
  const { root } = await open();
  vi.mocked(api.setAgentKeyword).mockRejectedValue('Konto nicht gefunden.');
  typeAgentKw(root, 'Agent');
  await settle();
  expect(alerts(agentKwSection(root))).toEqual(['Konto nicht gefunden.']);
  expect(agentKwInput(root).value).toBe('Agent');
});

test('saving the agent keyword leaves the processed switch alone', async () => {
  const { root } = await open(base({ processed_keyword: true }));
  vi.mocked(api.setAgentKeyword).mockResolvedValue(base({ processed_keyword: true, agent_keyword: 'Agent' }));
  typeAgentKw(root, 'Agent');
  await settle();
  expect(root.querySelector<HTMLInputElement>('#set-processed-keyword')!.checked).toBe(true);
  expect(api.setProcessedKeyword).not.toHaveBeenCalled();
});
