import { beforeEach, expect, test, vi } from 'vitest';
import type { AccountStatus, ActivityEntry, IndexOverview } from './api';
import { setLanguage } from './i18n';

const statusDispose = vi.fn();
const statusUpdate = vi.fn();

vi.mock('./status', async (importOriginal) => {
  const real = await importOriginal<typeof import('./status')>();
  return {
    ...real,
    mountStatus: vi.fn((panel: HTMLElement) => {
      panel.append(Object.assign(document.createElement('p'), { textContent: 'status-inhalt' }));
      return { update: statusUpdate, dispose: statusDispose };
    }),
  };
});
vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  return {
    ...real,
    api: {
      ...real.api, getIndexStatus: vi.fn(), listActivity: vi.fn(), undoAction: vi.fn(), onActivity: vi.fn(), onIndex: vi.fn(),
      getSpamToday: vi.fn(), onSpamMoved: vi.fn(),
    },
  };
});

const { api } = await import('./api');
const { mountHome } = await import('./home');
const { mountStatus } = await import('./status');

const settle = () => new Promise((r) => setTimeout(r, 0));

const account = (over: Partial<AccountStatus> = {}): AccountStatus => ({
  account_id: 1, address: 'office@musterfirma.example.com', sync_state: 'idle', last_sync_at: null, last_error: null,
  total_messages: 100, headers_synced: 100, text_synced: 100, text_failed: 0, indexed: 100,
  attachments_total: 0, attachments_done: 0, attachments_failed: 0, attachments_skipped_size: 0, ...over,
});

const STDIO = 'C:\\Programme\\Mailbrain\\mailbrain-mcp-stdio.exe';

const overview = (over: Partial<IndexOverview> = {}): IndexOverview => ({
  index: { messages: 0, indexed: 0, pending_index: 0, failed_index: 0, pending_embed: 0, failed_embed: 0 },
  model_state: 'ready', mcp_url: 'http://127.0.0.1:47601/mcp', mcp_error: null,
  stdio_path: STDIO, vectors_error: null,
  storage: { db_bytes: 0, vectors_bytes: 0, model_bytes: 0, attachment_cache_bytes: 0 },
  model_expected_bytes: 0, compute: { device: 'CPU', threads: 1, logical_cpus: 1 },
  usage: { memory_bytes: 0, cpu_percent: 0 }, ...over,
});

const entry = (id: number, over: Partial<ActivityEntry> = {}): ActivityEntry => ({
  id, ts: 1_700_000_000 + id, client_name: 'Claude Code', tool: `tool_${id}`, kind: 'read', account_id: 1,
  message_id: null, params_json: '{}', ok: true, result: { code: 'status_read' } as ActivityEntry['result'],
  message_subject: null, message_from: null, undo_available: false, undone: false, ...over,
});

const actions = () => ({ onChanged: vi.fn(), onAddAgent: vi.fn(), onOpenActivity: vi.fn() });
const button = (root: HTMLElement, text: string) =>
  [...root.querySelectorAll('button')].find((b) => b.textContent === text)!;

async function open(accounts: AccountStatus[], a = actions()) {
  const root = document.createElement('div');
  const home = mountHome(root, accounts, a);
  await settle();
  return { root, home, a };
}

beforeEach(() => {
  vi.clearAllMocks();
  setLanguage('en');
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview());
  vi.mocked(api.listActivity).mockResolvedValue([]);
  vi.mocked(api.onActivity).mockResolvedValue(() => {});
  vi.mocked(api.onIndex).mockResolvedValue(() => {});
  vi.mocked(api.getSpamToday).mockResolvedValue([]);
  vi.mocked(api.onSpamMoved).mockResolvedValue(() => {});
});

test('one card per account with its badge: up to date, indexing NN %, error', async () => {
  const { root } = await open([
    account(),
    account({ account_id: 2, address: 'anna@example.org', sync_state: 'syncing', total_messages: 200, text_synced: 136 }),
    account({ account_id: 3, address: 'x@example.net', sync_state: 'auth_failed' }),
  ]);
  const cards = [...root.querySelectorAll('.home-accounts > article')];
  expect(cards).toHaveLength(3);
  const badge = (i: number) => cards[i]!.querySelector<HTMLElement>('wa-badge')!;
  expect(badge(0).textContent).toBe('Up to date');
  expect(badge(0).getAttribute('variant')).toBe('success');
  expect(badge(1).textContent).toBe('Indexing 68 %');
  expect(badge(1).getAttribute('variant')).toBe('brand');
  expect(cards[1]!.querySelector('wa-progress-bar')!.getAttribute('value')).toBe('68');
  expect(cards[1]!.querySelector('wa-progress-bar')!.getAttribute('label')).toContain('anna@example.org');
  expect(badge(2).textContent).toBe('Sign-in failed');
  expect(badge(2).getAttribute('variant')).toBe('danger');
  expect(cards[0]!.querySelector('h2')!.textContent).toBe('office@musterfirma.example.com');
});

test('a card shows the counts and the last fetch; an uncounted mailbox is indeterminate', async () => {
  const { root } = await open([
    account({ total_messages: 12480, attachments_total: 3910, last_sync_at: Math.floor(Date.now() / 1000) - 120 }),
    account({ account_id: 2, sync_state: 'syncing', total_messages: 0, text_synced: 0 }),
  ]);
  const cards = [...root.querySelectorAll('.home-accounts > article')];
  expect(cards[0]!.querySelector('p')!.textContent).toBe('12,480 emails · 3,910 attachments · fetched 2 min ago');
  expect(cards[1]!.querySelector('wa-badge')!.textContent).toBe('Syncing');
  expect(cards[1]!.querySelector('wa-progress-bar')!.hasAttribute('indeterminate')).toBe(true);
});

test('update redraws the cards and passes the snapshot to the details', async () => {
  const { root, home } = await open([account()]);
  home.update([account(), account({ account_id: 2, address: 'b@example.org' })]);
  expect(root.querySelectorAll('.home-accounts > article')).toHaveLength(2);
  expect(statusUpdate).toHaveBeenCalledTimes(1);
});

test('the sync, password, remove and index controls stay in the details section', async () => {
  const a = actions();
  const { root } = await open([account()], a);
  const details = root.querySelector('details.home-details')!;
  expect(details.querySelector('section.home-status')!.textContent).toContain('status-inhalt');
  expect(mountStatus).toHaveBeenCalledWith(expect.any(HTMLElement), [expect.anything()], a.onChanged);
});

test('Latest agent actions: the newest three agent rows, not the user or the app itself', async () => {
  vi.mocked(api.listActivity).mockResolvedValue([
    entry(9, { client_name: '' }),
    entry(8, { client_name: 'Mailbrain' }),
    entry(7, { client_name: 'Benutzer' }),
    entry(6), entry(5, { message_subject: 'Angebot', message_from: 'a@example.org' }), entry(4), entry(3),
  ]);
  const { root } = await open([account()]);
  const rows = [...root.querySelectorAll('.latest-item')];
  expect(rows.map((r) => r.querySelector('.latest-title')!.textContent)).toEqual([
    'tool_6', 'tool_5: a@example.org – Angebot', 'tool_4',
  ]);
  expect(rows[0]!.textContent).toContain('Claude Code');
});

test('Latest agent actions: empty text, and "All" opens Activity', async () => {
  const { root, a } = await open([account()]);
  expect(root.querySelector('.latest-list')!.children).toHaveLength(0);
  expect(root.querySelector<HTMLElement>('.home-latest p.muted')!.hidden).toBe(false);
  button(root, 'All').click();
  expect(a.onOpenActivity).toHaveBeenCalled();
});

test('Undo only where the entry is undoable today, with a confirmation, then the list reloads', async () => {
  vi.mocked(api.listActivity).mockResolvedValue([
    entry(4, { kind: 'write', undo_available: true }),
    entry(3, { kind: 'write', undo_available: false }),
    entry(2, { kind: 'write', undo_available: true, undone: true }),
  ]);
  vi.mocked(api.undoAction).mockResolvedValue({ code: 'status_read' } as never);
  const { root } = await open([account()]);
  expect([...root.querySelectorAll('.latest-item')].map((r) => !!button(r as HTMLElement, 'Undo'))).toEqual([true, false, false]);
  button(root, 'Undo').click();
  expect(api.undoAction).not.toHaveBeenCalled();
  expect(root.textContent).toContain('Undo this action?');
  button(root, 'Yes, undo').click();
  await settle();
  expect(api.undoAction).toHaveBeenCalledWith(4);
  expect(vi.mocked(api.listActivity).mock.calls.length).toBeGreaterThan(1);
});

test('an activity event reloads the latest actions', async () => {
  let fire: () => void = () => {};
  vi.mocked(api.onActivity).mockImplementation(async (cb) => {
    fire = cb;
    return () => {};
  });
  const { root } = await open([account()]);
  vi.mocked(api.listActivity).mockResolvedValue([entry(1)]);
  fire();
  await settle();
  expect(root.querySelectorAll('.latest-item')).toHaveLength(1);
});

test('Connect an agent shows the bridge path with a copy button, and + Add agent opens Agents', async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
  const { root, a } = await open([account()]);
  const card = root.querySelector<HTMLElement>('.home-connect')!;
  expect(card.querySelector('.bridge-path')!.textContent).toBe(STDIO);
  button(card, 'Copy path').click();
  await settle();
  expect(writeText).toHaveBeenCalledWith(STDIO);
  expect(card.textContent).toContain('Copied.');
  button(card, '+ Add agent').click();
  expect(a.onAddAgent).toHaveBeenCalled();
  Reflect.deleteProperty(navigator, 'clipboard');
});

test('without a bridge path the HTTP command with the address of the server is shown', async () => {
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview({ stdio_path: null }));
  const { root } = await open([account()]);
  const card = root.querySelector<HTMLElement>('.home-connect')!;
  expect(card.querySelector('.bridge-path')!.textContent).toContain('claude mcp add --transport http mailbrain http://127.0.0.1:47601/mcp');
  expect(card.textContent).not.toContain('47600');
  expect(button(card, 'Copy command')).toBeDefined();
});

test('an index event updates the bridge box', async () => {
  let fire: (o: IndexOverview) => void = () => {};
  vi.mocked(api.onIndex).mockImplementation(async (cb) => {
    fire = cb;
    return () => {};
  });
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview({ stdio_path: null }));
  const { root } = await open([account()]);
  fire(overview({ stdio_path: 'C:\\x\\bridge.exe' }));
  expect(root.querySelector('.bridge-path')!.textContent).toBe('C:\\x\\bridge.exe');
});

test('dispose stops the status panel and the listeners once', async () => {
  const off = vi.fn();
  vi.mocked(api.onActivity).mockResolvedValue(off);
  vi.mocked(api.onIndex).mockResolvedValue(off);
  vi.mocked(api.onSpamMoved).mockResolvedValue(off);
  const { root, home } = await open([account()]);
  home.dispose();
  home.dispose();
  await settle();
  expect(statusDispose).toHaveBeenCalledTimes(1);
  expect(off).toHaveBeenCalledTimes(3);
  expect(root.children.length).toBe(0);
});

const spamLine = (card: Element) => card.querySelector('.home-spam')?.textContent ?? null;
const cards = (root: HTMLElement) => [...root.querySelectorAll('.home-accounts > article')];

/** Unix seconds of the local midnight that starts the day of `d`. */
const midnight = (d: Date) => Math.floor(new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() / 1000);

test('the spam counter shows only on cards of accounts with the filter on, also for 0', async () => {
  vi.mocked(api.getSpamToday).mockResolvedValue([{ account_id: 1, moved: 3 }, { account_id: 3, moved: 0 }]);
  const { root } = await open([account(), account({ account_id: 2 }), account({ account_id: 3 })]);
  expect(api.getSpamToday).toHaveBeenCalledWith(midnight(new Date()));
  expect(cards(root).map(spamLine)).toEqual(['Moved to spam today: 3', null, 'Moved to spam today: 0']);
});

test('the spam counter is German', async () => {
  setLanguage('de');
  vi.mocked(api.getSpamToday).mockResolvedValue([{ account_id: 1, moved: 1250 }]);
  const { root } = await open([account()]);
  expect(spamLine(cards(root)[0]!)).toBe('Heute in Spam: 1.250');
});

test('the spam counter stays on the cards when a status snapshot redraws them', async () => {
  vi.mocked(api.getSpamToday).mockResolvedValue([{ account_id: 1, moved: 2 }]);
  const { root, home } = await open([account()]);
  home.update([account({ total_messages: 101 })]);
  expect(spamLine(cards(root)[0]!)).toBe('Moved to spam today: 2');
});

test('spam-moved and the activity event reload the spam counter', async () => {
  let moved: (accountId: number) => void = () => {};
  let activity: () => void = () => {};
  vi.mocked(api.onSpamMoved).mockImplementation(async (cb) => {
    moved = cb;
    return () => {};
  });
  vi.mocked(api.onActivity).mockImplementation(async (cb) => {
    activity = cb;
    return () => {};
  });
  vi.mocked(api.getSpamToday).mockResolvedValue([{ account_id: 1, moved: 0 }]);
  const { root } = await open([account()]);
  expect(spamLine(cards(root)[0]!)).toBe('Moved to spam today: 0');
  vi.mocked(api.getSpamToday).mockResolvedValue([{ account_id: 1, moved: 1 }]);
  moved(1);
  await settle();
  expect(spamLine(cards(root)[0]!)).toBe('Moved to spam today: 1');
  // "Not spam" in the activity log takes one back.
  vi.mocked(api.getSpamToday).mockResolvedValue([{ account_id: 1, moved: 0 }]);
  activity();
  await settle();
  expect(spamLine(cards(root)[0]!)).toBe('Moved to spam today: 0');
});

test('a late spam count answer does not replace a newer one', async () => {
  let moved: (accountId: number) => void = () => {};
  vi.mocked(api.onSpamMoved).mockImplementation(async (cb) => {
    moved = cb;
    return () => {};
  });
  const answers: ((v: { account_id: number; moved: number }[]) => void)[] = [];
  vi.mocked(api.getSpamToday).mockImplementation(() => new Promise((r) => { answers.push(r); }));
  const { root } = await open([account()]);
  moved(1);
  answers[1]!([{ account_id: 1, moved: 5 }]);
  await settle();
  answers[0]!([{ account_id: 1, moved: 4 }]);
  await settle();
  expect(spamLine(cards(root)[0]!)).toBe('Moved to spam today: 5');
});

test('the spam counter starts again at the next local midnight', async () => {
  vi.useFakeTimers();
  try {
    const evening = new Date(2026, 11, 10, 23, 59, 0);
    vi.setSystemTime(evening);
    vi.mocked(api.getSpamToday).mockResolvedValue([{ account_id: 1, moved: 7 }]);
    const root = document.createElement('div');
    const home = mountHome(root, [account()], actions());
    await vi.advanceTimersByTimeAsync(0);
    expect(api.getSpamToday).toHaveBeenLastCalledWith(midnight(evening));
    vi.mocked(api.getSpamToday).mockResolvedValue([{ account_id: 1, moved: 0 }]);
    await vi.advanceTimersByTimeAsync(61_000);
    expect(api.getSpamToday).toHaveBeenLastCalledWith(midnight(new Date(2026, 11, 11)));
    expect(spamLine(cards(root)[0]!)).toBe('Moved to spam today: 0');
    home.dispose();
    vi.mocked(api.getSpamToday).mockClear();
    await vi.advanceTimersByTimeAsync(2 * 86_400_000);
    expect(api.getSpamToday).not.toHaveBeenCalled();
  } finally {
    vi.useRealTimers();
  }
});
