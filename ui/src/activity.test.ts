import { beforeEach, expect, test, vi } from 'vitest';
import type { ActivityEntry, UiMessage } from './api';
import { setLanguage } from './i18n';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  return {
    ...real,
    api: { ...real.api, listActivity: vi.fn(), undoAction: vi.fn(), getMessageView: vi.fn(), onActivity: vi.fn() },
  };
});

const { api } = await import('./api');
const { mountActivity } = await import('./activity');

/** A full backend page: ids `top` down to `top - 99`. */
const fullPage = (top: number) => Array.from({ length: 100 }, (_, i) => entry(top - i));

/** A result the backend stored as plain text (rows from before message codes). */
const legacy = (text: string): UiMessage => ({ code: 'legacy_text', params: { text } });

const settle = () => new Promise((r) => setTimeout(r, 0));

/** Text of the visible alerts. */
const alerts = (root: HTMLElement) =>
  [...root.querySelectorAll<HTMLElement>('.error[role="alert"]')].filter((e) => !e.hidden).map((e) => e.textContent).join(' | ');

const entry = (id: number, over: Partial<ActivityEntry> = {}): ActivityEntry => ({
  id, ts: 1_700_000_000 + id, client_name: 'Claude Code', tool: 'search_mails', kind: 'read',
  account_id: 1, message_id: null, params_json: '{}', ok: true, result: legacy('3 Treffer'),
  message_subject: null, message_from: null, undo_available: false, undone: false, ...over,
});

let activityCb: () => void;
const unlisten = vi.fn();

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(api.onActivity).mockImplementation(async (cb) => {
    activityCb = cb;
    return unlisten;
  });
});

async function open(entries: ActivityEntry[] = []) {
  vi.mocked(api.listActivity).mockResolvedValue(entries);
  const root = document.createElement('div');
  const dispose = mountActivity(root);
  await settle();
  return { root, dispose };
}

const button = (root: HTMLElement, text: string) =>
  [...root.querySelectorAll('button')].find((b) => b.textContent === text)!;

test('renders entries newest first with read/write classes, client, tool, mail and result', async () => {
  const { root } = await open([
    entry(3, { kind: 'write', tool: 'move_mail', result: legacy('verschoben'), client_name: 'Skript' }),
    entry(2, { message_id: 9, message_subject: 'Rechnung 42', message_from: 'Anna <a@b.at>' }),
  ]);
  expect(api.listActivity).toHaveBeenCalledWith(undefined);
  const items = [...root.querySelectorAll('li.entry')];
  expect(items.map((i) => i.classList.contains('write'))).toEqual([true, false]);
  expect(items[1]!.classList.contains('read')).toBe(true);
  expect(items[0]!.textContent).toContain('Skript');
  expect(items[0]!.textContent).toContain('move_mail');
  expect(items[0]!.textContent).toContain('verschoben');
  expect(items[1]!.textContent).toContain('Anna <a@b.at>');
  expect(items[1]!.textContent).toContain('Rechnung 42');
  expect(items[1]!.textContent).toContain('3 Treffer');
});

test('a failed call is marked', async () => {
  const { root } = await open([entry(1, { ok: false, result: legacy('Fehler: Nicht gefunden') })]);
  expect(root.querySelector('li.entry')!.classList.contains('failed')).toBe(true);
});

test('empty state', async () => {
  const { root } = await open([]);
  expect(root.textContent).toContain('Noch keine Zugriffe. Verbinde einen Agent im Bereich „Agents".');
  expect(root.querySelector('li.entry')).toBeNull();
});

test('filter buttons reload with the kind', async () => {
  const { root } = await open([entry(1)]);
  button(root, 'Lesend').click();
  await settle();
  expect(api.listActivity).toHaveBeenLastCalledWith('read');
  expect(button(root, 'Lesend').getAttribute('aria-pressed')).toBe('true');
  button(root, 'Schreibend').click();
  await settle();
  expect(api.listActivity).toHaveBeenLastCalledWith('write');
  button(root, 'Alle').click();
  await settle();
  expect(api.listActivity).toHaveBeenLastCalledWith(undefined);
});

test('Mehr laden passes the last id and appends', async () => {
  const { root } = await open(fullPage(300));
  vi.mocked(api.listActivity).mockResolvedValue([entry(200), entry(199)]);
  button(root, 'Mehr laden').click();
  await settle();
  expect(api.listActivity).toHaveBeenLastCalledWith(undefined, 201);
  expect(root.querySelectorAll('li.entry').length).toBe(102);
});

test('Mehr laden keeps the filter and disappears after an empty page', async () => {
  const { root } = await open([entry(5)]);
  vi.mocked(api.listActivity).mockResolvedValue(fullPage(105));
  button(root, 'Lesend').click();
  await settle();
  vi.mocked(api.listActivity).mockResolvedValue([]);
  button(root, 'Mehr laden').click();
  await settle();
  expect(api.listActivity).toHaveBeenLastCalledWith('read', 6);
  expect(button(root, 'Mehr laden').hidden).toBe(true);
});

test('clicking an entry with a message opens the mail as text', async () => {
  const subject = '<img src=x onerror=alert(1)>';
  const { root } = await open([entry(1, { message_id: 9, message_subject: subject })]);
  vi.mocked(api.getMessageView).mockResolvedValue({
    subject, from: '<b>x</b>', date: 1_700_000_000, text: 'Hallo <script>1</script>\nZeile 2',
  });
  root.querySelector<HTMLElement>('li.entry button')!.click();
  await settle();
  expect(api.getMessageView).toHaveBeenCalledWith(9);
  const text = root.querySelector('.mail-text')!;
  expect(text.textContent).toBe('Hallo <script>1</script>\nZeile 2');
  expect(root.querySelector('img')).toBeNull();
  expect(root.querySelector('script')).toBeNull();
  expect(root.querySelector('b')).toBeNull();
  expect(root.querySelector('.mail-panel')!.textContent).toContain(subject);
  button(root, 'Schließen').click();
  expect(root.querySelector('.mail-panel')).toBeNull();
});

test('an entry without a message is not clickable', async () => {
  const { root } = await open([entry(1)]);
  expect(root.querySelector('li.entry button')).toBeNull();
});

test('an error from getMessageView is shown', async () => {
  const { root } = await open([entry(1, { message_id: 9 })]);
  vi.mocked(api.getMessageView).mockRejectedValue('Mail nicht gefunden.');
  root.querySelector<HTMLElement>('li.entry button')!.click();
  await settle();
  expect(alerts(root)).toBe('Mail nicht gefunden.');
  expect(root.querySelector('.mail-text')).toBeNull();
});

test('a list error is shown', async () => {
  vi.mocked(api.listActivity).mockRejectedValue('Datenbank gesperrt.');
  const root = document.createElement('div');
  mountActivity(root);
  await settle();
  expect(alerts(root)).toBe('Datenbank gesperrt.');
});

test('activity-changed reloads the first page with the current filter', async () => {
  const { root } = await open([entry(1)]);
  vi.mocked(api.listActivity).mockResolvedValue([entry(2, { kind: 'write' })]);
  button(root, 'Schreibend').click();
  await settle();
  expect(root.querySelectorAll('li.entry').length).toBe(1);
  vi.mocked(api.listActivity).mockClear();
  vi.mocked(api.listActivity).mockResolvedValue([entry(7, { kind: 'write' })]);
  activityCb();
  await settle();
  expect(api.listActivity).toHaveBeenCalledTimes(1);
  expect(api.listActivity).toHaveBeenCalledWith('write');
  expect(root.querySelectorAll('li.entry').length).toBe(2);
});

test('after dispose events are ignored and the listener is removed', async () => {
  const { dispose } = await open([entry(1)]);
  dispose();
  expect(unlisten).toHaveBeenCalledTimes(1);
  vi.mocked(api.listActivity).mockClear();
  activityCb();
  await settle();
  expect(api.listActivity).not.toHaveBeenCalled();
});

const writeEntry = (id: number, over: Partial<ActivityEntry> = {}) =>
  entry(id, { kind: 'write', tool: 'move_email', result: legacy('Mail verschoben'), message_id: 4, ...over });

test('undo button only on write entries with undo_available', async () => {
  const { root } = await open([
    writeEntry(4, { undo_available: true }),
    writeEntry(3),
    entry(2, { undo_available: true }),
    writeEntry(1, { undone: true }),
  ]);
  const items = [...root.querySelectorAll('li.entry')];
  expect(items.map((i) => [...i.querySelectorAll('button')].some((b) => b.textContent === 'Rückgängig'))).toEqual([
    true, false, false, false,
  ]);
  expect(items[3]!.textContent).toContain('rückgängig gemacht');
  expect(items[0]!.textContent).not.toContain('rückgängig gemacht');
});

test('undo asks inline, then calls undoAction and reloads the list', async () => {
  const { root } = await open([writeEntry(4, { undo_available: true })]);
  button(root, 'Rückgängig').click();
  expect(api.undoAction).not.toHaveBeenCalled();
  expect(root.textContent).toContain('Aktion rückgängig machen?');

  vi.mocked(api.undoAction).mockResolvedValue({ code: 'undone' });
  vi.mocked(api.listActivity).mockClear();
  vi.mocked(api.listActivity).mockResolvedValue([writeEntry(4, { undone: true })]);
  button(root, 'Ja, rückgängig').click();
  await settle();
  expect(api.undoAction).toHaveBeenCalledWith(4);
  expect(api.listActivity).toHaveBeenCalledTimes(1);
  expect(root.querySelector('li.entry')!.textContent).toContain('rückgängig gemacht');
  expect(button(root, 'Rückgängig')).toBeUndefined();
});

test('Abbrechen closes the undo confirmation without a call', async () => {
  const { root } = await open([writeEntry(4, { undo_available: true })]);
  button(root, 'Rückgängig').click();
  button(root, 'Abbrechen').click();
  expect(api.undoAction).not.toHaveBeenCalled();
  expect(root.textContent).not.toContain('Aktion rückgängig machen?');
  expect(button(root, 'Rückgängig')).toBeDefined();
});

test('an undo error goes into the alert element and keeps the button', async () => {
  const { root } = await open([writeEntry(4, { undo_available: true })]);
  button(root, 'Rückgängig').click();
  vi.mocked(api.undoAction).mockRejectedValue('Die Mail wurde inzwischen verschoben.');
  button(root, 'Ja, rückgängig').click();
  await settle();
  expect(alerts(root)).toBe('Die Mail wurde inzwischen verschoben.');
  expect(button(root, 'Rückgängig')).toBeDefined();
});

test('an undo in flight keeps its confirm button disabled after a reload', async () => {
  const { root } = await open([writeEntry(4, { undo_available: true })]);
  button(root, 'Rückgängig').click();
  let done!: (v: UiMessage) => void;
  vi.mocked(api.undoAction).mockImplementation(() => new Promise((r) => { done = r; }));
  button(root, 'Ja, rückgängig').click();
  vi.mocked(api.listActivity).mockResolvedValue([writeEntry(4, { undo_available: true })]);
  activityCb();
  await settle();
  const yes = button(root, 'Ja, rückgängig');
  expect(!yes || yes.disabled).toBe(true);
  yes?.click();
  expect(api.undoAction).toHaveBeenCalledTimes(1);
  done({ code: 'undone' });
  await settle();
});

test('an activity event keeps the pages loaded with "Mehr laden"', async () => {
  const { root } = await open(fullPage(300));
  vi.mocked(api.listActivity).mockResolvedValue(fullPage(200));
  button(root, 'Mehr laden').click();
  await settle();
  expect(root.querySelectorAll('li.entry').length).toBe(200);
  vi.mocked(api.listActivity).mockResolvedValue([{ ...entry(301), result: legacy('#301') }, ...fullPage(300).slice(0, 99)]);
  activityCb();
  await settle();
  expect(root.querySelectorAll('li.entry').length).toBe(201);
  expect(root.querySelector('li.entry')!.textContent).toContain('#301');
});

test('a full page without overlap replaces the list', async () => {
  // The result names the id, so the rendered rows show which entries are listed.
  const page = (top: number) => fullPage(top).map((e) => ({ ...e, result: legacy(`#${e.id}`) }));
  const { root } = await open(page(100));
  vi.mocked(api.listActivity).mockResolvedValue(page(300));
  activityCb();
  await settle();
  const shown = [...root.querySelectorAll('li.entry .entry-result')].map((r) => r.textContent);
  expect(shown).toEqual(page(300).map((e) => `#${e.id}`));
  expect(button(root, 'Mehr laden').hidden).toBe(false);
});

test('an unchanged row keeps its node and the focus', async () => {
  const { root } = await open([writeEntry(4, { undo_available: true }), entry(3)]);
  document.body.append(root);
  const li = root.querySelector('li.entry')!;
  const undoButton = button(root, 'Rückgängig');
  undoButton.focus();
  vi.mocked(api.listActivity).mockResolvedValue([entry(5), writeEntry(4, { undo_available: true }), entry(3)]);
  activityCb();
  await settle();
  expect(root.querySelectorAll('li.entry').length).toBe(3);
  expect(root.querySelectorAll('li.entry')[1]).toBe(li);
  expect(document.activeElement).toBe(undoButton);
  root.remove();
});

test('"Mehr laden" is hidden for a short page', async () => {
  const { root } = await open(Array.from({ length: 40 }, (_, i) => entry(40 - i)));
  expect(button(root, 'Mehr laden').hidden).toBe(true);
});

test('a changed entry is re-rendered', async () => {
  const { root } = await open([writeEntry(4, { undo_available: true }), entry(3)]);
  vi.mocked(api.listActivity).mockResolvedValue([writeEntry(4, { undone: true }), entry(3)]);
  activityCb();
  await settle();
  expect(root.querySelector('li.entry')!.textContent).toContain('rückgängig gemacht');
  expect(button(root, 'Rückgängig')).toBeUndefined();
});

test('after an undo outside the newest page the entry is marked undone locally', async () => {
  const { root } = await open([...fullPage(300).slice(0, 99), writeEntry(4, { undo_available: true })]);
  button(root, 'Rückgängig').click();
  vi.mocked(api.undoAction).mockResolvedValue({ code: 'undone' });
  vi.mocked(api.listActivity).mockResolvedValue(fullPage(300).slice(0, 99));
  button(root, 'Ja, rückgängig').click();
  await settle();
  const last = [...root.querySelectorAll('li.entry')].at(-1)!;
  expect(last.textContent).toContain('rückgängig gemacht');
});

test('a failed list fetch after a successful undo still shows the entry as undone', async () => {
  const { root } = await open([writeEntry(4, { undo_available: true })]);
  button(root, 'Rückgängig').click();
  vi.mocked(api.undoAction).mockResolvedValue({ code: 'undone' });
  vi.mocked(api.listActivity).mockRejectedValue('Datenbank gesperrt.');
  button(root, 'Ja, rückgängig').click();
  await settle();
  expect(root.querySelector('li.entry')!.textContent).toContain('rückgängig gemacht');
  expect(button(root, 'Ja, rückgängig')).toBeUndefined();
  expect(alerts(root)).toBe('Datenbank gesperrt.');
});

test('the local undone mark survives an event reload that overtakes the undo reload', async () => {
  const newest = fullPage(300).slice(0, 99);
  const { root } = await open([...newest, writeEntry(4, { undo_available: true })]);
  button(root, 'Rückgängig').click();
  vi.mocked(api.undoAction).mockResolvedValue({ code: 'undone' });
  let first!: (v: ActivityEntry[]) => void;
  vi.mocked(api.listActivity).mockImplementationOnce(() => new Promise((r) => { first = r; }));
  button(root, 'Ja, rückgängig').click();
  await settle();
  vi.mocked(api.listActivity).mockResolvedValue(newest);
  activityCb();
  await settle();
  first(newest);
  await settle();
  const last = [...root.querySelectorAll('li.entry')].at(-1)!;
  expect(last.textContent).toContain('rückgängig gemacht');
  expect(button(root, 'Rückgängig')).toBeUndefined();
});

test('an agent client named "user" is not shown as the user', async () => {
  setLanguage('en');
  try {
    const { root } = await open([entry(1, { client_name: 'user', kind: 'write', tool: 'move_mail', result: legacy('ok') })]);
    const row = root.querySelector('li.entry')?.textContent ?? '';
    expect(row).toContain('user');
    expect(row).not.toContain('User');
  } finally {
    setLanguage('de');
  }
});

test('a coded result and the user client are shown in the language of the window', async () => {
  const rows = [
    entry(3, { client_name: '', kind: 'write', tool: 'mark_all_processed', result: { code: 'processed_all', params: { n: 1 } } }),
    entry(2, { client_name: 'Benutzer', kind: 'write', tool: 'undo', result: { code: 'undone' } }),
    entry(1, { ok: false, result: { code: 'error_not_found', params: { entity: 'email' } } }),
  ];
  try {
    const { root } = await open(rows);
    const text = () => [...root.querySelectorAll('li.entry')].map((i) => i.textContent ?? '');
    expect(text()[0]).toContain('Benutzer');
    expect(text()[0]).toContain('1 Mail als bearbeitet markiert');
    expect(text()[1]).toContain('Benutzer');
    expect(text()[1]).toContain('Rückgängig gemacht');
    expect(text()[2]).toContain('Fehler: Mail nicht gefunden');
    setLanguage('en');
    const { root: en } = await open(rows);
    const shown = [...en.querySelectorAll('li.entry')].map((i) => i.textContent ?? '');
    expect(shown[0]).toContain('User');
    expect(shown[0]).toContain('1 email marked as processed');
    expect(shown[1]).toContain('Undone');
    expect(shown[2]).toContain('Error: email not found');
  } finally {
    setLanguage('de');
  }
});

test('reports the newest id of the unfiltered list, not of a filtered one', async () => {
  vi.mocked(api.listActivity).mockResolvedValue([entry(7), entry(5)]);
  const root = document.createElement('div');
  const onNewest = vi.fn();
  mountActivity(root, onNewest);
  await settle();
  expect(onNewest).toHaveBeenCalledWith(7);

  onNewest.mockClear();
  vi.mocked(api.listActivity).mockResolvedValue([entry(5, { kind: 'write' })]);
  button(root, 'Schreibend').click();
  await settle();
  expect(onNewest).not.toHaveBeenCalled();

  vi.mocked(api.listActivity).mockResolvedValue([entry(9), entry(7), entry(5)]);
  activityCb();
  button(root, 'Alle').click();
  await settle();
  expect(onNewest).toHaveBeenLastCalledWith(9);
});

const spamEntry = (id: number, over: Partial<ActivityEntry> = {}) =>
  entry(id, {
    kind: 'write', tool: 'spam_filter', client_name: 'Mailbrain', message_id: 9,
    params_json: JSON.stringify({ from: 'x@bad.com', subject: 'Gewinn', reason: 'Ein Lockangebot.' }),
    result: { code: 'moved_to_spam' }, undo_available: true, ...over,
  });

test('a spam filter row shows sender, subject and reason from its parameters and offers "Kein Spam"', async () => {
  const { root } = await open([spamEntry(5)]);
  const item = root.querySelector<HTMLElement>('li.entry')!;
  expect(item.textContent).toContain('x@bad.com – Gewinn');
  expect(item.querySelector('.entry-reason')!.textContent).toBe('Begründung: Ein Lockangebot.');
  expect(item.textContent).toContain('In den Spam-Ordner verschoben');
  expect(button(item, 'Rückgängig')).toBeUndefined();
  // The mail is gone locally: the row does not open it.
  expect(item.querySelector('button.entry-open')).toBeNull();

  vi.mocked(api.undoAction).mockResolvedValue({ code: 'undone' });
  button(item, 'Kein Spam').click();
  expect(api.undoAction).not.toHaveBeenCalled();
  expect(root.textContent).toContain('Mail zurück in den Posteingang legen?');
  vi.mocked(api.listActivity).mockResolvedValue([spamEntry(5, { undo_available: false, undone: true })]);
  button(root, 'Ja, kein Spam').click();
  await settle();
  expect(api.undoAction).toHaveBeenCalledWith(5);
  expect(root.querySelector('li.entry')!.textContent).toContain('rückgängig gemacht');
});

test('a spam filter row past the undo window says the mail is in the spam folder', async () => {
  const { root } = await open([spamEntry(5, { undo_available: false })]);
  const item = root.querySelector<HTMLElement>('li.entry')!;
  expect(item.querySelector('.entry-undo')).toBeNull();
  expect(item.querySelector('button')).toBeNull();
  expect(item.textContent).toContain('liegt im Spam-Ordner');
});

test('a taken back spam filter row does not claim the mail is in the spam folder', async () => {
  const { root } = await open([spamEntry(5, { undo_available: false, undone: true })]);
  const item = root.querySelector<HTMLElement>('li.entry')!;
  expect(item.textContent).toContain('rückgängig gemacht');
  expect(item.textContent).not.toContain('liegt im Spam-Ordner');
});

test('unreadable spam filter parameters fall back to the stored mail fields', async () => {
  const { root } = await open([spamEntry(5, { params_json: 'kaputt', message_from: 'a@b.at', message_subject: 'Hallo' })]);
  const item = root.querySelector<HTMLElement>('li.entry')!;
  expect(item.textContent).toContain('a@b.at – Hallo');
  expect(item.querySelector('.entry-reason')).toBeNull();
});

test('spam filter texts are English', async () => {
  setLanguage('en');
  try {
    const { root } = await open([spamEntry(5), spamEntry(4, { undo_available: false })]);
    const items = [...root.querySelectorAll<HTMLElement>('li.entry')];
    expect(items[0]!.querySelector('.entry-reason')!.textContent).toBe('Reason: Ein Lockangebot.');
    expect(button(items[0]!, 'Not spam')).toBeDefined();
    expect(items[1]!.textContent).toContain('is in the spam folder');
    button(items[0]!, 'Not spam').click();
    expect(root.textContent).toContain('Move the mail back to the inbox?');
    expect(button(root, 'Yes, not spam')).toBeDefined();
  } finally {
    setLanguage('de');
  }
});

test('a spam filter row with a score shows it before the reason', async () => {
  const withScore = (score: unknown, reason?: string) =>
    spamEntry(5, { params_json: JSON.stringify({ from: 'x@bad.com', subject: 'Gewinn', score, ...(reason ? { reason } : {}) }) });
  let { root } = await open([withScore(92, 'Ein Lockangebot.')]);
  expect(root.querySelector('.entry-reason')!.textContent).toBe('92 % – Ein Lockangebot.');
  ({ root } = await open([withScore(92)]));
  expect(root.querySelector('.entry-reason')!.textContent).toBe('92 %');
  ({ root } = await open([withScore('92', 'Grund.')]));
  expect(root.querySelector('.entry-reason')!.textContent).toBe('Begründung: Grund.');
  ({ root } = await open([withScore(null)]));
  expect(root.querySelector('.entry-reason')).toBeNull();
});

test('the score of a spam filter row is shown the same way in English', async () => {
  setLanguage('en');
  try {
    const { root } = await open([
      spamEntry(5, { params_json: JSON.stringify({ score: 85, reason: 'Looks fake.' }) }),
      spamEntry(4, { params_json: JSON.stringify({ reason: 'Looks fake.' }) }),
    ]);
    const reasons = [...root.querySelectorAll('.entry-reason')].map((e) => e.textContent);
    expect(reasons).toEqual(['85 % – Looks fake.', 'Reason: Looks fake.']);
  } finally {
    setLanguage('de');
  }
});
