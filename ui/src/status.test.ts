import { afterEach, expect, test, vi } from 'vitest';
import type { AccountStatus, IndexOverview } from './api';
import {
  attachmentsLabel, formatBytes, lastSyncLabel, progressLabel, progressPercent, renderIndex, renderStatus, stateLabel,
} from './status';

const base: AccountStatus = {
  account_id: 1, address: 'a@b.at', sync_state: 'syncing', last_sync_at: null, last_error: null,
  total_messages: 12500, headers_synced: 4000, text_synced: 2500, text_failed: 0, indexed: 2000,
  attachments_total: 0, attachments_done: 0, attachments_failed: 0, attachments_skipped_size: 0,
};

test('progress label', () => expect(progressLabel(base)).toBe('2.500 von 12.500 Mails'));
test('progress label of one mail is singular', () =>
  expect(progressLabel({ ...base, text_synced: 1, total_messages: 1 })).toBe('1 von 1 Mail'));
test('progress label of many mails is plural with a thousands separator', () =>
  expect(progressLabel({ ...base, text_synced: 0, total_messages: 12500 })).toBe('0 von 12.500 Mails'));
test('progress label with failures', () =>
  expect(progressLabel({ ...base, text_failed: 3 })).toBe('2.500 von 12.500 Mails, 3 nicht lesbar'));
test('percent', () => expect(progressPercent(base)).toBe(20));
test('percent with empty mailbox is 100', () =>
  expect(progressPercent({ ...base, total_messages: 0, text_synced: 0 })).toBe(100));
test('percent never exceeds 100', () =>
  expect(progressPercent({ ...base, text_synced: 13000 })).toBe(100));
test('state labels', () => {
  expect(stateLabel({ ...base, sync_state: 'idle' })).toBe('Aktuell');
  expect(stateLabel(base)).toBe('Wird synchronisiert');
  expect(stateLabel({ ...base, sync_state: 'error' })).toBe('Fehler');
  expect(stateLabel({ ...base, sync_state: 'auth_failed' })).toBe('Anmeldung fehlgeschlagen');
});
test('last sync', () => {
  expect(lastSyncLabel(base, 1000)).toBe('noch nie');
  expect(lastSyncLabel({ ...base, last_sync_at: 990 }, 1000)).toBe('gerade eben');
  expect(lastSyncLabel({ ...base, last_sync_at: 1000 - 300 }, 1000)).toBe('vor 5 Min.');
  expect(lastSyncLabel({ ...base, last_sync_at: 10000 - 7200 }, 10000)).toBe('vor 2 Std.');
});
test('last sync older than a day is a local date', () => {
  const at = new Date(2026, 2, 5, 12, 0, 0).getTime() / 1000;
  expect(lastSyncLabel({ ...base, last_sync_at: at }, at + 3 * 86400)).toBe('05.03.2026');
});
test('error text is not interpreted as HTML', () => {
  const root = document.createElement('div');
  renderStatus(root, [{ ...base, sync_state: 'error', last_error: { code: 'legacy_text', params: { text: '<img src=x onerror=alert(1)>' } } }]);
  expect(root.querySelector('img')).toBeNull();
  expect(root.textContent).toContain('<img src=x');
});
test('re-render keeps the password input and its value', () => {
  const root = document.createElement('div');
  const failed: AccountStatus = { ...base, sync_state: 'auth_failed' };
  renderStatus(root, [failed]);
  const input = root.querySelector<HTMLInputElement>('input[type="password"]')!;
  expect(input).not.toBeNull();
  input.value = 'geheim';
  renderStatus(root, [{ ...failed, text_synced: 3000, headers_synced: 5000 }]);
  expect(root.querySelector('input[type="password"]')).toBe(input);
  expect(input.value).toBe('geheim');
  expect(root.textContent).toContain('3.000 von 12.500 Mails');
});
test('progress bar shows the percentage', () => {
  const root = document.createElement('div');
  renderStatus(root, [base]);
  expect(root.querySelector('wa-progress-bar')!.getAttribute('value')).toBe('20');
});
test('first sync without a count shows an indeterminate progress bar', () => {
  const root = document.createElement('div');
  const reading: AccountStatus = { ...base, total_messages: 0, text_synced: 0, headers_synced: 0 };
  renderStatus(root, [reading]);
  const bar = root.querySelector('wa-progress-bar')!;
  expect(bar.hasAttribute('value')).toBe(false);
  expect(bar.hasAttribute('indeterminate')).toBe(true);
  expect(root.textContent).toContain('Postfach wird gelesen');
  // Once counted, the same bar shows the percentage again.
  renderStatus(root, [base]);
  expect(root.querySelector('wa-progress-bar')).toBe(bar);
  expect(bar.getAttribute('value')).toBe('20');
  expect(root.textContent).toContain('2.500 von 12.500 Mails');
});
test('an idle empty mailbox is complete, not indeterminate', () => {
  const root = document.createElement('div');
  renderStatus(root, [{ ...base, sync_state: 'idle', total_messages: 0, text_synced: 0 }]);
  expect(root.querySelector('wa-progress-bar')!.getAttribute('value')).toBe('100');
  expect(progressLabel({ ...base, sync_state: 'idle', total_messages: 0, text_synced: 0 }))
    .toBe('0 von 0 Mails');
});

const noIndex = { messages: 0, indexed: 0, pending_index: 0, failed_index: 0, pending_embed: 0, failed_embed: 0 };

const overview = (over: Partial<IndexOverview> = {}): IndexOverview => ({
  index: { messages: 12500, indexed: 2500, pending_index: 0, failed_index: 0, pending_embed: 0, failed_embed: 0 },
  model_state: 'ready',
  mcp_url: 'http://127.0.0.1:47600/mcp',
  mcp_error: null,
  stdio_path: null,
  vectors_error: null,
  storage: { db_bytes: 12 * 1024 ** 2, vectors_bytes: 1.5 * 1024 ** 3, model_bytes: 0, attachment_cache_bytes: 0 },
  model_expected_bytes: 488_000_000,
  compute: { device: 'CPU', threads: 8, logical_cpus: 16 },
  usage: { memory_bytes: 400 * 1024 ** 2, cpu_percent: 12.4 },
  ...over,
});

test('sizes are formatted in MB or GB with a German comma', () => {
  expect(formatBytes(12 * 1024 ** 2)).toBe('12,0 MB');
  expect(formatBytes(1.5 * 1024 ** 3)).toBe('1,5 GB');
  expect(formatBytes(0)).toBe('0,0 MB');
});

const rows = (root: HTMLElement) => [...root.querySelectorAll<HTMLElement>('.stage')];
const iconLabel = (row: HTMLElement) => row.querySelector('.stage-icon')!.getAttribute('aria-label');

test('three stage rows with icon labels, counts and progress', () => {
  const root = document.createElement('div');
  const index = { messages: 31200, indexed: 12480, pending_index: 18720, failed_index: 0, pending_embed: 0, failed_embed: 0 };
  renderIndex(root, overview({
    index, model_state: 'loading', model_expected_bytes: 465 * 1024 ** 2,
    storage: { db_bytes: 12 * 1024 ** 2, vectors_bytes: 1.5 * 1024 ** 3, model_bytes: 312 * 1024 ** 2, attachment_cache_bytes: 0 },
  }), { index: 'ca. 4 Min.' });
  const [a, b, c] = rows(root);
  expect(rows(root)).toHaveLength(3);
  expect(a!.textContent).toContain('Mails durchsuchbar machen');
  expect(a!.textContent).toContain('12.480 von 31.200');
  expect(a!.textContent).toContain('ca. 4 Min.');
  expect(iconLabel(a!)).toBe('läuft');
  expect(a!.querySelector('wa-progress-bar')!.getAttribute('value')).toBe('40');
  expect(b!.textContent).toContain('Sprachmodell herunterladen');
  expect(b!.textContent).toContain('312 von 465 MB');
  expect(iconLabel(b!)).toBe('läuft');
  expect(c!.textContent).toContain('Semantische Suche aufbauen');
  expect(iconLabel(c!)).toBe('läuft');
});

test('icon labels for waiting and error', () => {
  const root = document.createElement('div');
  renderIndex(root, overview({ model_state: 'missing', index: noIndex }));
  expect(rows(root).map(iconLabel)).toEqual(['wartet', 'wartet', 'wartet']);
  expect(root.textContent).toContain('wird beim ersten Bedarf geladen');
  renderIndex(root, overview({ model_state: 'failed' }));
  expect(iconLabel(rows(root)[1]!)).toBe('Fehler');
  expect(root.textContent).toContain(
    'Sprachmodell konnte nicht geladen werden. Die Volltextsuche funktioniert weiter.',
  );
});

test('notes show only when there is something to say', () => {
  const root = document.createElement('div');
  renderIndex(root, overview());
  expect(root.textContent).not.toContain('nicht');
  expect(root.textContent).toContain('Sprachmodell bereit');
  const index = { messages: 100, indexed: 50, pending_index: 0, failed_index: 2, pending_embed: 0, failed_embed: 4 };
  renderIndex(root, overview({ index }));
  expect(root.textContent).toContain('2 Mails konnten nicht gelesen werden');
  expect(root.textContent).toContain('4 Mails ohne semantische Suche');
});

test('usage line and storage line', () => {
  const root = document.createElement('div');
  renderIndex(root, overview({ usage: { memory_bytes: 400 * 1024 ** 2, cpu_percent: 12.4 } }));
  expect(root.textContent).toContain('Auslastung');
  expect(root.textContent).toContain('Arbeitsspeicher 400,0 MB · CPU 12 % · Berechnung auf der CPU (8 von 16 Kernen)');
  expect(root.textContent).toContain('Datenbank 12,0 MB · Vektoren 1,5 GB · Modell 0,0 MB');
});

test('no innerHTML: markup in texts stays text', () => {
  const root = document.createElement('div');
  renderIndex(root, overview({ compute: { device: '<b>GPU</b>', threads: 1, logical_cpus: 4 } }));
  expect(root.querySelector('b')).toBeNull();
  expect(root.textContent).toContain('<b>GPU</b>');
});

test('vectors_error is an alert', () => {
  const root = document.createElement('div');
  renderIndex(root, overview({ vectors_error: { code: 'legacy_text', params: { text: 'Vektorspeicher defekt <b>x</b>' } } }));
  const err = root.querySelector('.error[role="alert"]')!;
  expect(err.textContent).toBe('Vektorspeicher defekt <b>x</b>');
  expect(root.querySelector('b')).toBeNull();
  renderIndex(root, overview());
  expect(root.querySelector('.error:not([hidden])')).toBeNull();
});

test('renderIndex with null clears the section', () => {
  const root = document.createElement('div');
  renderIndex(root, overview());
  renderIndex(root, null);
  expect(root.textContent).toBe('');
});

test('headers synced, text still coming: index bar shows the real share', () => {
  const root = document.createElement('div');
  renderIndex(root, overview({ index: { messages: 31200, indexed: 2000, pending_index: 0, failed_index: 0, pending_embed: 0, failed_embed: 0 } }));
  const a = rows(root)[0]!;
  expect(iconLabel(a)).toBe('läuft');
  expect(a.querySelector('wa-progress-bar')!.getAttribute('value')).toBe('6');
  expect(a.textContent).toContain('2.000 von 31.200');
});

test('everything done: stages at 100 percent, finished model shows only its size', () => {
  const root = document.createElement('div');
  renderIndex(root, overview({
    index: { messages: 100, indexed: 100, pending_index: 0, failed_index: 0, pending_embed: 0, failed_embed: 0 },
    storage: { db_bytes: 0, vectors_bytes: 0, model_bytes: 470 * 1024 ** 2, attachment_cache_bytes: 0 }, model_expected_bytes: 465 * 1024 ** 2,
  }));
  for (const r of rows(root)) {
    expect(iconLabel(r)).toBe('fertig');
    expect(r.querySelector('wa-progress-bar')!.getAttribute('value')).toBe('100');
  }
  expect(rows(root)[1]!.textContent).toContain('470,0 MB');
  expect(rows(root)[1]!.textContent).not.toContain(' von ');
});

test('model loading from disk: no byte count, indeterminate bar', () => {
  const root = document.createElement('div');
  renderIndex(root, overview({ model_state: 'loading', storage: { db_bytes: 0, vectors_bytes: 0, model_bytes: 500 * 1024 ** 2, attachment_cache_bytes: 0 }, model_expected_bytes: 465 * 1024 ** 2 }));
  const b = rows(root)[1]!;
  expect(b.textContent).toContain('Sprachmodell wird geladen');
  expect(b.textContent).not.toContain(' von ');
  expect(b.querySelector('wa-progress-bar')!.hasAttribute('value')).toBe(false);
});

const select = (root: HTMLElement) => root.querySelector<HTMLSelectElement>('select.threads-select')!;
const withThreads = (threads: number, cpus = 16) =>
  overview({ compute: { device: 'CPU', threads, logical_cpus: cpus } });

afterEach(() => {
  vi.useRealTimers();
  document.body.replaceChildren();
});

test('thread select offers 1..N with the current value and the texts', () => {
  const root = document.createElement('div');
  renderIndex(root, withThreads(8, 12));
  const s = select(root);
  expect([...s.options].map((o) => o.value)).toEqual(Array.from({ length: 12 }, (_, i) => String(i + 1)));
  expect(s.value).toBe('8');
  expect(root.textContent).toContain('Rechenkerne für die semantische Suche');
  expect(root.textContent).toContain('von 12');
  expect(root.textContent).toContain('Standard ist die Hälfte. Mehr Kerne rechnen schneller, bremsen aber andere Programme.');
});

const SAVED = 'Wird ab dem nächsten Stapel verwendet. Aufräumarbeiten der Vektordatenbank übernehmen die Zahl nach einem Neustart.';

function choose(s: HTMLSelectElement, value: number): void {
  s.value = String(value);
  s.dispatchEvent(new Event('change'));
}

test('a change is sent after 500 ms, disables the select until the answer and confirms', async () => {
  vi.useFakeTimers();
  const root = document.createElement('div');
  let resolve!: (o: IndexOverview) => void;
  const onSetThreads = vi.fn(() => new Promise<IndexOverview>((r) => { resolve = r; }));
  renderIndex(root, withThreads(8), {}, onSetThreads);
  const s = select(root);
  choose(s, 4);
  await vi.advanceTimersByTimeAsync(499);
  expect(onSetThreads).not.toHaveBeenCalled();
  expect(s.disabled).toBe(false);
  await vi.advanceTimersByTimeAsync(1);
  expect(onSetThreads).toHaveBeenCalledWith(4);
  expect(s.disabled).toBe(true);
  resolve(withThreads(4));
  await vi.advanceTimersByTimeAsync(0);
  expect(s.disabled).toBe(false);
  expect(s.value).toBe('4');
  expect(root.textContent).toContain(SAVED);
});

test('three quick changes send only the last value once', async () => {
  vi.useFakeTimers();
  const root = document.createElement('div');
  const onSetThreads = vi.fn(async (n: number) => withThreads(n));
  renderIndex(root, withThreads(8), {}, onSetThreads);
  const s = select(root);
  choose(s, 2);
  await vi.advanceTimersByTimeAsync(300);
  choose(s, 3);
  await vi.advanceTimersByTimeAsync(300);
  choose(s, 5);
  await vi.advanceTimersByTimeAsync(499);
  expect(onSetThreads).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  expect(onSetThreads).toHaveBeenCalledTimes(1);
  expect(onSetThreads).toHaveBeenCalledWith(5);
});

test('a re-render while the change waits for its timer does not reset the select', async () => {
  vi.useFakeTimers();
  const root = document.createElement('div');
  document.body.append(root);
  renderIndex(root, withThreads(8), {}, async (n) => withThreads(n));
  const s = select(root);
  choose(s, 3);
  renderIndex(root, withThreads(8));
  expect(s.value).toBe('3');
  await vi.advanceTimersByTimeAsync(500);
  expect(s.value).toBe('3');
});

test('a focused select gets its focus back after the answer', async () => {
  vi.useFakeTimers();
  const root = document.createElement('div');
  document.body.append(root);
  renderIndex(root, withThreads(8), {}, async (n) => withThreads(n));
  const s = select(root);
  s.focus();
  choose(s, 3);
  await vi.advanceTimersByTimeAsync(500);
  expect(s.disabled).toBe(false);
  expect(document.activeElement).toBe(s);

  s.blur();
  choose(s, 2);
  await vi.advanceTimersByTimeAsync(500);
  expect(document.activeElement).not.toBe(s);
});

test('the note is a status region and the select is described by the count and the hint', () => {
  const root = document.createElement('div');
  renderIndex(root, withThreads(8));
  const note = root.querySelector('.threads-note')!;
  expect(note.getAttribute('role')).toBe('status');
  const ids = select(root).getAttribute('aria-describedby')!.split(' ');
  const described = ids.map((id) => root.querySelector(`#${id}`)!.textContent);
  expect(described[0]).toBe('von 16');
  expect(described[1]).toContain('Standard ist die Hälfte');
});

test('confirmation disappears after 5 s and nothing is left after dispose', async () => {
  vi.useFakeTimers();
  const root = document.createElement('div');
  renderIndex(root, withThreads(8), {}, async () => withThreads(2));
  const s = select(root);
  choose(s, 2);
  await vi.advanceTimersByTimeAsync(500);
  const note = () => [...root.querySelectorAll<HTMLElement>('.threads-note')].find((n) => !n.hidden);
  expect(note()?.textContent).toBe(SAVED);
  await vi.advanceTimersByTimeAsync(5000);
  expect(note()).toBeUndefined();

  choose(s, 3);
  await vi.advanceTimersByTimeAsync(500);
  renderIndex(root, null);
  expect(vi.getTimerCount()).toBe(0);
});

test('dispose clears a change that is still waiting for its timer', async () => {
  vi.useFakeTimers();
  const root = document.createElement('div');
  const onSetThreads = vi.fn(async (n: number) => withThreads(n));
  renderIndex(root, withThreads(8), {}, onSetThreads);
  choose(select(root), 3);
  renderIndex(root, null);
  expect(vi.getTimerCount()).toBe(0);
  await vi.advanceTimersByTimeAsync(1000);
  expect(onSetThreads).not.toHaveBeenCalled();
});

test('a backend error is shown as an alert and the select is usable again', async () => {
  vi.useFakeTimers();
  const root = document.createElement('div');
  renderIndex(root, withThreads(8, 12), {}, () => Promise.reject('Bitte eine Zahl zwischen 1 und 12 wählen.'));
  const s = select(root);
  choose(s, 5);
  await vi.advanceTimersByTimeAsync(500);
  expect(s.disabled).toBe(false);
  const err = [...root.querySelectorAll('.error[role="alert"]')].find((e) => e.textContent !== '')!;
  expect(err.textContent).toBe('Bitte eine Zahl zwischen 1 und 12 wählen.');
  expect(s.value).toBe('8');
});

test('re-render keeps the select and does not reset a focused one', () => {
  const root = document.createElement('div');
  document.body.append(root);
  renderIndex(root, withThreads(8));
  const s = select(root);
  s.focus();
  s.value = '3';
  renderIndex(root, withThreads(8));
  expect(select(root)).toBe(s);
  expect(s.value).toBe('3');
  s.blur();
  renderIndex(root, withThreads(6));
  expect(s.value).toBe('6');
});

test('a re-render during the request does not reset the select', async () => {
  vi.useFakeTimers();
  const root = document.createElement('div');
  let resolve!: (o: IndexOverview) => void;
  renderIndex(root, withThreads(8), {}, () => new Promise<IndexOverview>((r) => { resolve = r; }));
  const s = select(root);
  choose(s, 4);
  await vi.advanceTimersByTimeAsync(500);
  renderIndex(root, withThreads(8));
  expect(s.value).toBe('4');
  resolve(withThreads(4));
  await vi.advanceTimersByTimeAsync(0);
  expect(s.disabled).toBe(false);
});

test('attachments label counts done of total and unreadable ones', () => {
  expect(attachmentsLabel({ ...base, attachments_total: 40, attachments_done: 12 })).toBe('Anhänge: 12 von 40');
  expect(attachmentsLabel({ ...base, attachments_total: 1200, attachments_done: 1000, attachments_failed: 3 }))
    .toBe('Anhänge: 1.000 von 1.200, 3 nicht lesbar');
  expect(attachmentsLabel(base)).toBeNull();
});
test('attachments label names the too large ones', () => {
  expect(attachmentsLabel({ ...base, attachments_total: 40, attachments_done: 40, attachments_skipped_size: 2 }))
    .toBe('Anhänge: 40 von 40, 2 zu groß');
  expect(attachmentsLabel({ ...base, attachments_total: 40, attachments_done: 12, attachments_failed: 1, attachments_skipped_size: 1500 }))
    .toBe('Anhänge: 12 von 40, 1 nicht lesbar, 1.500 zu groß');
  expect(attachmentsLabel({ ...base, attachments_skipped_size: 3 })).toBe('Anhänge: 3 zu groß');
});
test('the attachments line is hidden while there is nothing to read', () => {
  const root = document.createElement('div');
  renderStatus(root, [base]);
  const line = root.querySelector<HTMLElement>('.attachments-text')!;
  expect(line.hidden).toBe(true);
  renderStatus(root, [{ ...base, attachments_total: 5, attachments_done: 2 }]);
  expect(line.hidden).toBe(false);
  expect(line.textContent).toBe('Anhänge: 2 von 5');
  renderStatus(root, [base]);
  expect(line.hidden).toBe(true);
});
test('the storage line shows the attachment cache', () => {
  const root = document.createElement('div');
  renderIndex(root, overview({
    storage: { db_bytes: 12 * 1024 ** 2, vectors_bytes: 1.5 * 1024 ** 3, model_bytes: 0, attachment_cache_bytes: 3 * 1024 ** 2 },
  }));
  expect(root.textContent).toContain('Modell 0,0 MB · Anhang-Cache 3,0 MB');
});

const second: AccountStatus = {
  ...base, account_id: 2, address: 'c@d.at', sync_state: 'idle', total_messages: 40, text_synced: 40,
  attachments_total: 8, attachments_done: 3,
};
const cardsOf = (root: HTMLElement) => Array.from(root.children) as HTMLElement[];

test('two accounts give two cards in order with their own values', () => {
  const root = document.createElement('div');
  renderStatus(root, [base, second]);
  const [one, two] = cardsOf(root);
  expect(cardsOf(root)).toHaveLength(2);
  expect(one!.querySelector('h2')!.textContent).toBe('a@b.at');
  expect(one!.textContent).toContain('Wird synchronisiert');
  expect(one!.textContent).toContain('2.500 von 12.500 Mails');
  expect(one!.textContent).not.toContain('Anhänge');
  expect(two!.querySelector('h2')!.textContent).toBe('c@d.at');
  expect(two!.textContent).toContain('Aktuell');
  expect(two!.textContent).toContain('40 von 40 Mails');
  expect(two!.textContent).toContain('Anhänge: 3 von 8');
});

test('updates keep the cards, the typed password and the focus', () => {
  const root = document.createElement('div');
  document.body.append(root);
  const failed2: AccountStatus = { ...second, sync_state: 'auth_failed' };
  renderStatus(root, [base, failed2]);
  const [one, two] = cardsOf(root);
  const input = two!.querySelector<HTMLInputElement>('input[type="password"]')!;
  input.focus();
  input.value = 'halb';
  renderStatus(root, [{ ...base, text_synced: 3000 }, failed2]);
  expect(one!.textContent).toContain('3.000 von 12.500 Mails');
  renderStatus(root, [{ ...base, text_synced: 3000 }, { ...failed2, last_error: { code: 'legacy_text', params: { text: 'x' } } }]);
  expect(cardsOf(root)).toEqual([one, two]);
  expect(two!.querySelector('input[type="password"]')).toBe(input);
  expect(input.value).toBe('halb');
  expect(document.activeElement).toBe(input);
  root.remove();
});

test('a new account adds a card, a removed one drops its card only', () => {
  const root = document.createElement('div');
  renderStatus(root, [base, second]);
  const [one, two] = cardsOf(root);
  renderStatus(root, [base, second, { ...base, account_id: 3, address: 'e@f.at' }]);
  expect(cardsOf(root)).toHaveLength(3);
  expect(cardsOf(root).slice(0, 2)).toEqual([one, two]);
  expect(cardsOf(root)[2]!.querySelector('h2')!.textContent).toBe('e@f.at');
  renderStatus(root, [base, { ...base, account_id: 3, address: 'e@f.at' }]);
  expect(cardsOf(root)).toHaveLength(2);
  expect(cardsOf(root)[0]).toBe(one);
  expect(root.textContent).not.toContain('c@d.at');
  renderStatus(root, []);
  expect(cardsOf(root)).toHaveLength(0);
});

test('a card keeps its place when accounts arrive in a new order', () => {
  const root = document.createElement('div');
  renderStatus(root, [base, second]);
  const [one, two] = cardsOf(root);
  renderStatus(root, [second, base]);
  expect(cardsOf(root)).toEqual([two, one]);
});

test('password inputs of different cards have different ids', () => {
  const root = document.createElement('div');
  renderStatus(root, [base, second]);
  const ids = Array.from(root.querySelectorAll('input[type="password"]')).map((i) => i.id);
  expect(new Set(ids).size).toBe(2);
  for (const card of cardsOf(root)) {
    const input = card.querySelector('input')!;
    expect(card.querySelector<HTMLLabelElement>('label')!.htmlFor).toBe(input.id);
  }
});

test('the removal confirm names the address and what is deleted', () => {
  const root = document.createElement('div');
  renderStatus(root, [base, second]);
  expect(cardsOf(root)[1]!.querySelector('wa-dialog p')!.textContent).toBe(
    'Konto „c@d.at“ entfernen? Mailbrain löscht seinen lokalen Index, seine Einstellungen ' +
    '(Rechte-Stufe, Signaturen, erlaubte Empfänger, Anweisungen, Schreibstil) und das gespeicherte Passwort. ' +
    'Am Mailserver wird nichts gelöscht, auch Entwürfe bleiben dort.',
  );
});

test('each card and its controls have accessible names with the address', () => {
  const root = document.createElement('div');
  renderStatus(root, [{ ...base, sync_state: 'auth_failed' }, { ...second, sync_state: 'auth_failed' }]);
  const names: string[] = [];
  for (const [card, address] of cardsOf(root).map((c, i) => [c, i === 0 ? 'a@b.at' : 'c@d.at'] as const)) {
    const heading = card.querySelector('h2')!;
    expect(heading.id).not.toBe('');
    expect(card.getAttribute('aria-labelledby')).toBe(heading.id);
    const label = (text: string) =>
      Array.from(card.querySelectorAll('button')).find((b) => b.textContent === text)!.getAttribute('aria-label');
    expect(label('Jetzt synchronisieren')).toBe(`Konto ${address} jetzt synchronisieren`);
    expect(label('Konto entfernen')).toBe(`Konto ${address} entfernen`);
    expect(label('Passwort aktualisieren')).toBe(`Passwort für ${address} aktualisieren`);
    const progress = card.querySelector('wa-progress-bar')!.getAttribute('label')!;
    expect(progress).toBe(`Fortschritt der Synchronisation von ${address}`);
    names.push(heading.id, label('Jetzt synchronisieren')!, label('Konto entfernen')!, label('Passwort aktualisieren')!, progress);
  }
  expect(new Set(names).size).toBe(names.length);
});
