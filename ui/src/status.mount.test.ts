import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { AccountStatus, IndexOverview } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  return {
    ...real,
    api: { getIndexStatus: vi.fn(), onIndex: vi.fn(), syncNow: vi.fn(), setEmbedThreads: vi.fn(), updatePassword: vi.fn(), removeAccount: vi.fn() },
  };
});

const { api } = await import('./api');
const { mountStatus, POLL_MS } = await import('./status');

const account: AccountStatus = {
  account_id: 1, address: 'a@b.at', sync_state: 'idle', last_sync_at: null, last_error: null,
  total_messages: 3, headers_synced: 3, text_synced: 3, text_failed: 0, indexed: 3,
  attachments_total: 0, attachments_done: 0, attachments_failed: 0, attachments_skipped_size: 0,
};

const overview = (indexed: number, pending: number): IndexOverview => ({
  index: { messages: 100, indexed, pending_index: pending, failed_index: 0, pending_embed: 0, failed_embed: 0 },
  model_state: 'ready', mcp_url: null, mcp_error: null, stdio_path: null, vectors_error: null,
  storage: { db_bytes: 0, vectors_bytes: 0, model_bytes: 0, attachment_cache_bytes: 0 },
  model_expected_bytes: 500, compute: { device: 'CPU', threads: 4, logical_cpus: 16 }, usage: { memory_bytes: 0, cpu_percent: 0 },
});

let indexCb: (o: IndexOverview) => void;

beforeEach(() => {
  vi.resetAllMocks();
  vi.useFakeTimers();
  vi.mocked(api.onIndex).mockImplementation(async (cb) => {
    indexCb = cb;
    return () => {};
  });
});
afterEach(() => vi.useRealTimers());

const mount = async (first: IndexOverview) => {
  vi.mocked(api.getIndexStatus).mockResolvedValue(first);
  const panel = document.createElement('div');
  const status = mountStatus(panel, [account], () => {});
  await vi.advanceTimersByTimeAsync(0);
  return { panel, status };
};

test('the poll interval is 5 s', () => {
  expect(POLL_MS).toBe(5000);
});

test('polls every 5 s while a stage is active and stops on dispose', async () => {
  const { status } = await mount(overview(10, 90));
  expect(api.getIndexStatus).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(5000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(2);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(4);
  status.dispose();
  await vi.advanceTimersByTimeAsync(10_000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(4);
});

test('no polling when everything is done, restarts when an event shows activity', async () => {
  const { status } = await mount(overview(100, 0));
  await vi.advanceTimersByTimeAsync(10_000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(1);
  indexCb(overview(50, 50));
  await vi.advanceTimersByTimeAsync(5000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(2);
  status.dispose();
});

test('polling stops once the poll answer shows everything done', async () => {
  const { status } = await mount(overview(10, 90));
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview(100, 0));
  await vi.advanceTimersByTimeAsync(5000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(2);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(2);
  status.dispose();
});

test('a stale poll answer does not overwrite a newer event', async () => {
  const { panel, status } = await mount(overview(10, 90));
  let resolvePoll!: (o: IndexOverview) => void;
  vi.mocked(api.getIndexStatus).mockReturnValue(new Promise((r) => { resolvePoll = r; }));
  await vi.advanceTimersByTimeAsync(5000);
  indexCb(overview(60, 40));
  expect(panel.textContent).toContain('60 von 100');
  resolvePoll(overview(20, 80));
  await vi.advanceTimersByTimeAsync(0);
  expect(panel.textContent).toContain('60 von 100');
  expect(panel.textContent).not.toContain('20 von 100');
  status.dispose();
});

test('remaining time appears once enough samples exist', async () => {
  const { panel, status } = await mount(overview(0, 100));
  for (let i = 1; i <= 6; i++) {
    vi.mocked(api.getIndexStatus).mockResolvedValue(overview(i * 2, 100 - i * 2));
    await vi.advanceTimersByTimeAsync(5000);
  }
  expect(panel.textContent).toContain('ca. 4 Min.');
  status.dispose();
});

const withIndex = (index: Partial<IndexOverview['index']>, model: IndexOverview['model_state']): IndexOverview => {
  const o = overview(0, 0);
  return { ...o, model_state: model, index: { ...o.index, ...index } };
};

test('no poll on an empty mailbox', async () => {
  const { status } = await mount(withIndex({ messages: 0 }, 'ready'));
  await vi.advanceTimersByTimeAsync(10_000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(1);
  status.dispose();
});

test('no poll when the model is missing but nothing waits for it', async () => {
  const { status } = await mount(withIndex({ messages: 100, indexed: 100 }, 'missing'));
  await vi.advanceTimersByTimeAsync(10_000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(1);
  status.dispose();
});

test('polls while the semantic stage waits for the model', async () => {
  const { status } = await mount(withIndex({ messages: 100, indexed: 100, pending_embed: 50 }, 'missing'));
  await vi.advanceTimersByTimeAsync(5000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(2);
  status.dispose();
});

test('a failed model with pending embeddings does not keep the poll alive', async () => {
  const o = withIndex({ messages: 100, indexed: 100, pending_embed: 10 }, 'failed');
  const { status } = await mount(o);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(1);
  status.dispose();
});

test('remaining time ignores the waiting period before a stage turns active', async () => {
  const waiting = (): IndexOverview => ({
    ...withIndex({ messages: 1000, indexed: 1000, pending_embed: 900 }, 'loading'),
  });
  const { panel, status } = await mount(waiting());
  for (let i = 0; i < 6; i++) await vi.advanceTimersByTimeAsync(5000);
  for (let i = 1; i <= 6; i++) {
    const o = withIndex({ messages: 1000, indexed: 1000, pending_embed: 900 - i * 25 }, 'ready');
    vi.mocked(api.getIndexStatus).mockResolvedValue(o);
    await vi.advanceTimersByTimeAsync(5000);
  }
  // 5 mails/s over the active period only: 750 left -> ca. 3 Min.
  expect(panel.textContent).toContain('ca. 3 Min.');
  status.dispose();
});

test('a poll is skipped while the previous one is still in flight', async () => {
  const { status } = await mount(overview(10, 90));
  vi.mocked(api.getIndexStatus).mockReturnValue(new Promise(() => {}));
  await vi.advanceTimersByTimeAsync(6000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(2);
  status.dispose();
});

test('polling does not snap a focused thread select back, and setting the threads shows the answer', async () => {
  const { panel, status } = await mount(overview(10, 90));
  document.body.append(panel);
  const select = panel.querySelector<HTMLSelectElement>('select.threads-select')!;
  expect(select.value).toBe('4');
  select.focus();
  select.value = '2';
  await vi.advanceTimersByTimeAsync(5000);
  expect(select.value).toBe('2');
  select.blur();

  const answer = { ...overview(20, 80), compute: { device: 'CPU', threads: 2, logical_cpus: 16 } };
  vi.mocked(api.setEmbedThreads).mockResolvedValue(answer);
  select.dispatchEvent(new Event('change'));
  await vi.advanceTimersByTimeAsync(500);
  expect(api.setEmbedThreads).toHaveBeenCalledWith(2);
  expect(panel.textContent).toContain('2 von 16 Kernen');
  expect(panel.textContent).toContain('20 von 100');
  status.dispose();
  // Deliberately no `vi.getTimerCount()` check here: with the select focused, jsdom's focus
  // handling leaves one fake timer behind that production code did not create. The exact timer
  // count after dispose is asserted in status.test.ts; here only "no further polls" counts.
  const calls = vi.mocked(api.getIndexStatus).mock.calls.length;
  await vi.advanceTimersByTimeAsync(10_000);
  expect(api.getIndexStatus).toHaveBeenCalledTimes(calls);
  panel.remove();
});

const account2: AccountStatus = { ...account, account_id: 2, address: 'c@d.at' };

test('two accounts show two cards and the shared index and storage lines once', async () => {
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview(100, 0));
  const panel = document.createElement('div');
  const status = mountStatus(panel, [account, account2], () => {});
  await vi.advanceTimersByTimeAsync(0);
  expect(panel.querySelectorAll('h2')).toHaveLength(2);
  // Both accounts sit in one shared card.
  expect(panel.querySelectorAll('.card.account-list')).toHaveLength(1);
  expect(panel.querySelectorAll('.card.account-list > section.account')).toHaveLength(2);
  expect(panel.querySelectorAll('.index-root')).toHaveLength(1);
  expect(panel.textContent!.match(/Anhang-Cache/g)).toHaveLength(1);
  expect(panel.textContent!.match(/Auslastung/g)).toHaveLength(1);
  status.dispose();
});

test('confirming the removal of one card removes that account and then reports the change', async () => {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { this.open = false; };
  vi.mocked(api.getIndexStatus).mockResolvedValue(overview(100, 0));
  vi.mocked(api.removeAccount).mockResolvedValue(undefined);
  const changed = vi.fn();
  const panel = document.createElement('div');
  const status = mountStatus(panel, [account, account2], changed);
  await vi.advanceTimersByTimeAsync(0);
  const cards = Array.from(panel.querySelectorAll<HTMLElement>('section.account'));
  const buttons = (c: HTMLElement) => Array.from(c.querySelectorAll('button'));
  buttons(cards[1]!).find((b) => b.textContent === 'Konto entfernen')!.click();
  expect(cards[1]!.querySelector('dialog')!.open).toBe(true);
  expect(changed).not.toHaveBeenCalled();
  buttons(cards[1]!).find((b) => b.textContent === 'Entfernen')!.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(api.removeAccount).toHaveBeenCalledWith(2);
  expect(changed).toHaveBeenCalledTimes(1);
  // The caller refreshes; the card of the removed account goes, the other stays.
  status.update([account]);
  expect(panel.querySelectorAll('h2')).toHaveLength(1);
  expect(panel.querySelector('h2')!.textContent).toBe('a@b.at');
  status.dispose();
});
