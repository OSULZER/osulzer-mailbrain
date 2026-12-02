import { api, errorText, type AccountStatus, type IndexOverview } from './api';
import { el, errorLine, subscribe } from './dom';
import { formatNumber, mailCount } from './format';
import { locale, messageText, t } from './i18n';
import type { Key } from './i18n/de';
import { rate, remaining, stages, type Sample, type Stage, type StageState } from './progress';

export function stateLabel(s: AccountStatus): string {
  switch (s.sync_state) {
    case 'idle':
      return t('status.state_idle');
    case 'syncing':
      return t('status.state_syncing');
    case 'error':
      return t('status.state_error');
    case 'auth_failed':
      return t('status.state_auth_failed');
  }
}

/** The question before an account is removed; the status cards and the settings use the same text. */
export function removeConfirmText(address: string): string {
  return t('status.remove_confirm', { address });
}

/** The first sync has not counted the mailbox yet: no progress value to show. */
export function isIndeterminate(s: AccountStatus): boolean {
  return s.sync_state === 'syncing' && s.total_messages === 0;
}

export function progressLabel(s: AccountStatus): string {
  if (isIndeterminate(s)) return t('status.mailbox_reading');
  const total = mailCount(s.total_messages);
  return s.text_failed > 0
    ? t('status.progress_failed', { done: s.text_synced, total, failed: s.text_failed })
    : t('status.progress', { done: s.text_synced, total });
}

/**
 * "Attachments: 12 of 40" (or its German form), plus the unreadable and the too large ones; `null` while there is
 * nothing to show.
 */
export function attachmentsLabel(s: AccountStatus): string | null {
  const tooLarge = s.attachments_skipped_size > 0 ? t('status.attachments_too_large', { n: s.attachments_skipped_size }) : null;
  if (s.attachments_total <= 0) return tooLarge === null ? null : t('status.attachments', { text: tooLarge });
  const parts = [t('status.attachments_progress', { done: s.attachments_done, total: s.attachments_total })];
  if (s.attachments_failed > 0) parts.push(t('status.attachments_failed', { n: s.attachments_failed }));
  if (tooLarge !== null) parts.push(tooLarge);
  return parts.join(', ');
}

export function progressPercent(s: AccountStatus): number {
  if (s.total_messages <= 0) return 100;
  return Math.min(100, Math.floor((s.text_synced / s.total_messages) * 100));
}

export function lastSyncLabel(s: AccountStatus, nowSec: number): string {
  if (s.last_sync_at === null) return t('status.last_never');
  const diff = nowSec - s.last_sync_at;
  if (diff < 60) return t('status.last_now');
  if (diff < 3600) return t('status.last_minutes', { n: Math.floor(diff / 60) });
  if (diff < 86400) return t('status.last_hours', { n: Math.floor(diff / 3600) });
  return new Intl.DateTimeFormat(locale(), { day: '2-digit', month: '2-digit', year: 'numeric' })
    .format(new Date(s.last_sync_at * 1000));
}

interface Card {
  accountId: number;
  address: HTMLElement;
  state: HTMLElement;
  progress: HTMLElement;
  progressText: HTMLElement;
  attachments: HTMLElement;
  lastSync: HTMLElement;
  serverError: HTMLElement;
  actionError: HTMLElement;
  passwordRow: HTMLElement;
  password: HTMLInputElement;
  syncButton: HTMLButtonElement;
  removeButton: HTMLButtonElement;
  updateButton: HTMLButtonElement;
  dialogText: HTMLElement;
  /** Called after the account was removed. */
  onChanged: () => void;
}

const cards = new WeakMap<HTMLElement, Card>();

function setError(target: HTMLElement, text: string | null): void {
  target.textContent = text ?? '';
  target.hidden = !text;
}

/** Disables the button while the command runs; shows its error in the card, clears it on success. */
async function run(card: Card, button: HTMLButtonElement, action: () => Promise<void>): Promise<boolean> {
  button.disabled = true;
  try {
    await action();
    setError(card.actionError, null);
    return true;
  } catch (e) {
    setError(card.actionError, errorText(e));
    return false;
  } finally {
    button.disabled = false;
  }
}

function buildCard(initial: AccountStatus): { root: HTMLElement; card: Card } {
  // One block per account inside the shared accounts card.
  const root = el('section', 'account');
  const header = el('div', 'card-header');
  const address = el('h2');
  // Screen readers tell the cards apart by their address.
  address.id = `status-account-${initial.account_id}`;
  root.setAttribute('aria-labelledby', address.id);
  const state = el('span', 'state');
  header.append(address, state);

  const progress = el('wa-progress-bar');
  const progressText = el('p', 'progress-text');
  const attachments = el('p', 'muted attachments-text');
  attachments.hidden = true;
  const lastSync = el('p', 'muted');

  const serverError = el('p', 'error');
  serverError.setAttribute('role', 'alert');
  const actionError = el('p', 'error');
  actionError.setAttribute('role', 'alert');

  const passwordRow = el('div', 'field password-row');
  const passwordLabel = el('label', undefined, t('status.new_password'));
  const password = el('input');
  password.type = 'password';
  password.id = `update-password-${initial.account_id}`;
  password.autocomplete = 'off';
  passwordLabel.htmlFor = password.id;
  const updateButton = el('button', 'primary', t('status.update_password'));
  updateButton.type = 'button';
  passwordRow.append(passwordLabel, password, updateButton);

  const actions = el('div', 'actions');
  const syncButton = el('button', 'primary', t('status.sync_now'));
  syncButton.type = 'button';
  const removeButton = el('button', 'danger', t('status.remove'));
  removeButton.type = 'button';
  actions.append(syncButton, removeButton);

  const dialog = el('wa-dialog') as HTMLElement & { open: boolean };
  dialog.setAttribute('label', t('status.remove'));
  const dialogText = el('p');
  const dialogActions = el('div', 'actions');
  dialogActions.slot = 'footer';
  const confirmButton = el('button', 'danger', t('status.confirm_remove'));
  confirmButton.type = 'button';
  const cancelButton = el('button', undefined, t('common.cancel'));
  cancelButton.type = 'button';
  dialogActions.append(confirmButton, cancelButton);
  dialog.append(dialogText, dialogActions);

  root.append(header, progress, progressText, attachments, lastSync, serverError, passwordRow, actions, actionError, dialog);

  const card: Card = {
    accountId: initial.account_id, address, state, progress, progressText, attachments, lastSync,
    serverError, actionError, passwordRow, password, syncButton, removeButton, updateButton, dialogText,
    onChanged: () => {},
  };

  syncButton.addEventListener('click', () => {
    void run(card, syncButton, () => api.syncNow(card.accountId));
  });
  updateButton.addEventListener('click', () => {
    const value = password.value;
    if (value === '') {
      setError(card.actionError, t('status.password_missing'));
      return;
    }
    void run(card, updateButton, () => api.updatePassword(card.accountId, value)).then((ok) => {
      if (ok) password.value = '';
    });
  });
  removeButton.addEventListener('click', () => { dialog.open = true; });
  cancelButton.addEventListener('click', () => { dialog.open = false; });
  confirmButton.addEventListener('click', () => {
    void run(card, confirmButton, () => api.removeAccount(card.accountId)).then((ok) => {
      dialog.open = false;
      if (ok) card.onChanged();
    });
  });

  return { root, card };
}

function updateCard(card: Card, s: AccountStatus): void {
  card.address.textContent = s.address;
  // The visible texts stay short; the names say which account they belong to.
  card.progress.setAttribute('label', t('status.progress_aria', { address: s.address }));
  card.syncButton.setAttribute('aria-label', t('status.sync_aria', { address: s.address }));
  card.removeButton.setAttribute('aria-label', t('status.remove_aria', { address: s.address }));
  card.updateButton.setAttribute('aria-label', t('status.update_password_aria', { address: s.address }));
  card.state.textContent = stateLabel(s);
  card.state.dataset.state = s.sync_state;
  if (isIndeterminate(s)) {
    card.progress.removeAttribute('value');
    card.progress.setAttribute('indeterminate', '');
  } else {
    card.progress.removeAttribute('indeterminate');
    card.progress.setAttribute('value', String(progressPercent(s)));
  }
  card.progressText.textContent = progressLabel(s);
  const att = attachmentsLabel(s);
  card.attachments.textContent = att ?? '';
  card.attachments.hidden = att === null;
  card.lastSync.textContent = t('status.last_sync', { when: lastSyncLabel(s, Math.floor(Date.now() / 1000)) });
  setError(card.serverError, s.last_error ? messageText(s.last_error) : null);
  card.passwordRow.hidden = s.sync_state !== 'auth_failed';
  card.dialogText.textContent = removeConfirmText(s.address);
}

/**
 * Shows one block per account, in the order given ("card" below means that block). Cards are keyed by account id and updated in
 * place, so focus and typed input survive; a card of a removed account is dropped, a new account
 * gets a new card, and no other card is rebuilt. `onChanged` runs after an account was removed.
 */
export function renderStatus(
  root: HTMLElement, accounts: AccountStatus[], onChanged: () => void = () => {},
): void {
  const existing = new Map<number, HTMLElement>();
  for (const child of Array.from(root.children) as HTMLElement[]) {
    const card = cards.get(child);
    if (card) existing.set(card.accountId, child);
    else child.remove();
  }
  const wanted = new Set(accounts.map((a) => a.account_id));
  for (const [id, node] of existing) {
    if (!wanted.has(id)) {
      node.remove();
      existing.delete(id);
    }
  }
  accounts.forEach((s, index) => {
    let node = existing.get(s.account_id);
    if (!node) {
      const built = buildCard(s);
      cards.set(built.root, built.card);
      node = built.root;
    }
    const card = cards.get(node)!;
    card.onChanged = onChanged;
    updateCard(card, s);
    // Touch the DOM only when the position is wrong: moving a node would drop its focus.
    if (root.children[index] !== node) root.insertBefore(node, root.children[index] ?? null);
  });
}

const sizeFormat = () => new Intl.NumberFormat(locale(), { minimumFractionDigits: 1, maximumFractionDigits: 1 });

/** Binary units shown as MB / GB with one decimal and a German comma. */
export function formatBytes(bytes: number): string {
  const gb = 1024 ** 3;
  return bytes >= gb
    ? `${sizeFormat().format(bytes / gb)} GB`
    : `${sizeFormat().format(bytes / 1024 ** 2)} MB`;
}

const iconLabel = (state: StageState): string => t(`status.icon_${state}` as Key);
const ICON_GLYPH: Record<StageState, string> = { active: '', done: '✓', waiting: '', error: '!' };

/** Remaining-time texts per stage; a missing or null entry shows no estimate. */
export type Etas = Partial<Record<Stage['key'], string | null>>;

interface StageRow {
  root: HTMLElement;
  icon: HTMLElement;
  title: HTMLElement;
  bar: HTMLElement;
  count: HTMLElement;
  eta: HTMLElement;
  note: HTMLElement;
}

interface IndexView {
  card: HTMLElement;
  rows: Map<Stage['key'], StageRow>;
  usage: HTMLElement;
  usageText: HTMLElement;
  storage: HTMLElement;
  /** Created only while there is an error to show. */
  vectorsError: HTMLElement | null;
  threads: ThreadsControl;
}

/** Saves the thread count and resolves with the fresh overview; rejects with a German message. */
export type SetThreads = (threads: number) => Promise<IndexOverview>;

interface ThreadsControl {
  select: HTMLSelectElement;
  of: HTMLElement;
  note: HTMLElement;
  error: HTMLElement;
  busy: boolean;
  /** Set when the section is cleared; no confirmation timer may start afterwards. */
  gone: boolean;
  /** Last value known from the backend; restored when saving fails. */
  current: number;
  timer: number | undefined;
  /** Waits for the user to stop changing the select; only the last value is sent. */
  debounce: number | undefined;
  handler: SetThreads | undefined;
}

const THREADS_NOTE_MS = 5000;
const THREADS_DEBOUNCE_MS = 500;

function buildThreads(): { root: HTMLElement; control: ThreadsControl } {
  const root = el('div', 'threads');
  const row = el('div', 'threads-row');
  const label = el('label', undefined, t('status.threads_label'));
  const select = el('select', 'threads-select');
  select.id = 'embed-threads';
  label.htmlFor = select.id;
  const of = el('span', 'muted');
  of.id = 'embed-threads-of';
  row.append(label, select, of);
  const hint = el('p', 'muted', t('status.threads_hint'));
  hint.id = 'embed-threads-hint';
  select.setAttribute('aria-describedby', `${of.id} ${hint.id}`);
  const note = el('p', 'muted threads-note');
  note.setAttribute('role', 'status');
  note.hidden = true;
  const error = errorLine();
  root.append(row, hint, note, error);
  const control: ThreadsControl = { select, of, note, error, busy: false, gone: false, current: 1, timer: undefined, debounce: undefined, handler: undefined };

  function send(): void {
    control.debounce = undefined;
    const handler = control.handler;
    if (!handler || control.busy || control.gone) return;
    // A disabled select loses focus; remember it to give it back after the answer.
    const hadFocus = document.activeElement === select;
    control.busy = true;
    select.disabled = true;
    clearNote(control);
    setError(error, null);
    handler(Number(select.value)).then((o) => {
      control.current = o.compute.threads;
      select.value = String(o.compute.threads);
      if (control.gone) return;
      note.textContent = t('status.threads_saved');
      note.hidden = false;
      control.timer = window.setTimeout(() => clearNote(control), THREADS_NOTE_MS);
    }).catch((e: unknown) => {
      setError(error, errorText(e));
      select.value = String(control.current);
    }).finally(() => {
      control.busy = false;
      select.disabled = false;
      if (hadFocus && !control.gone) select.focus();
    });
  }

  select.addEventListener('change', () => {
    if (!control.handler || control.busy) return;
    window.clearTimeout(control.debounce);
    control.debounce = window.setTimeout(send, THREADS_DEBOUNCE_MS);
  });
  return { root, control };
}

function clearDebounce(c: ThreadsControl): void {
  window.clearTimeout(c.debounce);
  c.debounce = undefined;
}

function clearNote(c: ThreadsControl): void {
  if (c.timer !== undefined) window.clearTimeout(c.timer);
  c.timer = undefined;
  c.note.textContent = '';
  c.note.hidden = true;
}

function updateThreads(c: ThreadsControl, compute: IndexOverview['compute']): void {
  const cpus = Math.max(1, compute.logical_cpus);
  if (c.select.options.length !== cpus) {
    c.select.replaceChildren(...Array.from({ length: cpus }, (_, i) => {
      const o = el('option', undefined, String(i + 1));
      o.value = String(i + 1);
      return o;
    }));
  }
  c.of.textContent = t('status.threads_of', { n: cpus });
  c.current = compute.threads;
  // A poll must not snap back what the user is choosing or has just sent.
  if (!c.busy && c.debounce === undefined && document.activeElement !== c.select) c.select.value = String(compute.threads);
}

/** The rows stay in the DOM between updates so the spinning ring is not restarted on every refresh. */
const views = new WeakMap<HTMLElement, IndexView>();

const mbFormat = () => new Intl.NumberFormat(locale(), { maximumFractionDigits: 0 });

function countText(s: Stage): string {
  if (s.indeterminate) return '';
  if (s.key === 'model' && s.state === 'done') return formatBytes(s.done);
  if (s.unit === 'mails') return t('status.count', { done: s.done, total: s.total });
  if (s.total >= 1024 ** 3) return t('status.count_text', { done: formatBytes(s.done), total: formatBytes(s.total) });
  const mb = 1024 ** 2;
  return t('status.count_text', { done: mbFormat().format(s.done / mb), total: `${mbFormat().format(s.total / mb)} MB` });
}

function stagePercent(s: Stage): number {
  if (s.key === 'model' && s.state === 'done') return 100;
  if (s.total <= 0) return 0;
  return Math.min(100, Math.floor((s.done / s.total) * 100));
}

function buildRow(): StageRow {
  const root = el('div', 'stage');
  const icon = el('span', 'stage-icon');
  const body = el('div', 'stage-body');
  const head = el('div', 'stage-head');
  const title = el('span', 'stage-title');
  const count = el('span', 'stage-count');
  const eta = el('span', 'stage-eta');
  head.append(title, count, eta);
  const bar = el('wa-progress-bar');
  const note = el('p', 'muted stage-note');
  body.append(head, bar, note);
  root.append(icon, body);
  return { root, icon, title, bar, count, eta, note };
}

function buildView(): IndexView {
  const card = el('section', 'card');
  const rows = new Map<Stage['key'], StageRow>();
  for (const key of ['index', 'model', 'semantic'] as const) {
    const row = buildRow();
    rows.set(key, row);
    card.append(row.root);
  }
  const usage = el('div', 'usage');
  const usageText = el('p', 'muted');
  usage.append(el('h3', undefined, t('status.usage_title')), usageText);
  const storage = el('p', 'muted');
  const { root: threadsRoot, control: threads } = buildThreads();
  card.append(usage, threadsRoot, storage);
  return { card, rows, usage, usageText, storage, vectorsError: null, threads };
}

function updateRow(row: StageRow, s: Stage, eta: string | null): void {
  row.icon.dataset.state = s.state;
  row.icon.setAttribute('role', 'img');
  row.icon.setAttribute('aria-label', iconLabel(s.state));
  row.icon.textContent = ICON_GLYPH[s.state];
  row.title.textContent = s.title;
  if (s.indeterminate) {
    row.bar.removeAttribute('value');
    row.bar.setAttribute('indeterminate', '');
  } else {
    row.bar.removeAttribute('indeterminate');
    row.bar.setAttribute('value', String(stagePercent(s)));
  }
  row.bar.setAttribute('label', s.title);
  row.count.textContent = countText(s);
  row.eta.textContent = eta ?? '';
  row.eta.hidden = !eta;
  row.note.textContent = s.note ?? '';
  row.note.hidden = !s.note;
}

/** Renders the search index section; `null` clears it. `etas` are the remaining-time texts. */
export function renderIndex(
  root: HTMLElement, o: IndexOverview | null, etas: Etas = {}, setThreads?: SetThreads,
): void {
  if (!o) {
    const old = views.get(root);
    if (old) {
      old.threads.gone = true;
      clearNote(old.threads);
      clearDebounce(old.threads);
    }
    views.delete(root);
    root.replaceChildren();
    return;
  }
  let view = views.get(root);
  if (!view || view.card.parentElement !== root) {
    view = buildView();
    views.set(root, view);
    root.replaceChildren(view.card);
  }
  for (const s of stages(o)) updateRow(view.rows.get(s.key)!, s, etas[s.key] ?? null);

  if (o.vectors_error) {
    if (!view.vectorsError) {
      view.vectorsError = el('p', 'error');
      view.vectorsError.setAttribute('role', 'alert');
      view.card.insertBefore(view.vectorsError, view.usage);
    }
    view.vectorsError.textContent = messageText(o.vectors_error);
  } else if (view.vectorsError) {
    view.vectorsError.remove();
    view.vectorsError = null;
  }

  const { memory_bytes, cpu_percent } = o.usage;
  view.usageText.textContent =
    t('status.usage', {
      memory: formatBytes(memory_bytes), cpu: Math.round(cpu_percent), device: o.compute.device,
      threads: o.compute.threads, cpus: o.compute.logical_cpus,
    });
  view.threads.handler = setThreads;
  updateThreads(view.threads, o.compute);
  view.storage.textContent =
    t('status.storage', {
      db: formatBytes(o.storage.db_bytes), vectors: formatBytes(o.storage.vectors_bytes),
      model: formatBytes(o.storage.model_bytes), cache: formatBytes(o.storage.attachment_cache_bytes),
    });
}

export const POLL_MS = 5000;
const SAMPLE_WINDOW_MS = 60_000;

export interface StatusPanel {
  /** A new `status-changed` snapshot. */
  update(accounts: AccountStatus[]): void;
  dispose(): void;
}

/**
 * The start page status: one card with a block per account, plus the shared index section. The index is loaded when the start page opens and
 * follows `index-changed` while it stays open.
 */
export function mountStatus(
  panel: HTMLElement, accounts: AccountStatus[], onChanged: () => void,
): StatusPanel {
  const accountRoot = el('div', 'card account-list');
  const indexRoot = el('div', 'index-root');
  const indexError = el('p', 'error');
  indexError.setAttribute('role', 'alert');
  indexError.hidden = true;
  panel.append(accountRoot, indexRoot, indexError);
  let disposed = false;
  renderStatus(accountRoot, accounts, onChanged);

  const samples: Record<Stage['key'], Sample[]> = { index: [], model: [], semantic: [] };
  let counter = 0;
  let applied = 0;
  let timer: number | undefined;
  let inFlight = false;
  const prevState: Partial<Record<Stage['key'], string>> = {};

  const stop = (): void => {
    if (timer !== undefined) window.clearInterval(timer);
    timer = undefined;
  };

  /** `seq` is taken when the request starts (events take theirs on arrival); older answers are dropped. */
  const show = (o: IndexOverview, seq: number): void => {
    if (disposed || seq < applied) return;
    applied = seq;
    indexError.hidden = true;
    const now = Date.now();
    const list = stages(o);
    const etas: Etas = {};
    for (const s of list) {
      const own = samples[s.key];
      const last = own[own.length - 1];
      // Restart the measurement when the work restarts or the stage just began (no waiting time in it).
      if ((last && s.done < last.done) || (s.state === 'active' && prevState[s.key] !== 'active')) own.length = 0;
      prevState[s.key] = s.state;
      own.push({ t: now, done: s.done });
      while (own.length > 0 && own[0]!.t < now - SAMPLE_WINDOW_MS) own.shift();
      if (s.state === 'active') etas[s.key] = remaining(s.done, s.total, rate(own, now));
    }
    renderIndex(indexRoot, o, etas, setThreads);
    // Idle waits (empty mailbox, model not needed yet or failed) end the poll; the next event restarts it.
    const waitsForModel = o.index.pending_embed > 0 && o.model_state !== 'failed';
    const busy = list.some((s) => s.state === 'active' || (s.key === 'semantic' && s.state === 'waiting' && waitsForModel));
    if (!busy) stop();
    else if (timer === undefined) timer = window.setInterval(poll, POLL_MS);
  };

  const setThreads: SetThreads = async (n) => {
    const o = await api.setEmbedThreads(n);
    show(o, ++counter);
    return o;
  };

  function poll(): void {
    if (disposed || inFlight) return;
    inFlight = true;
    const seq = ++counter;
    api.getIndexStatus().then((o) => show(o, seq)).catch(() => {
      // The next poll or event brings the state; the error line is for the first load only.
    }).finally(() => {
      inFlight = false;
    });
  }

  const unlisten = subscribe(api.onIndex((o) => show(o, ++counter)));
  const first = ++counter;
  api.getIndexStatus().then((o) => show(o, first)).catch((e: unknown) => {
    if (disposed) return;
    indexError.textContent = errorText(e);
    indexError.hidden = false;
  });

  return {
    update: (next) => renderStatus(accountRoot, next, onChanged),
    dispose: () => {
      disposed = true;
      stop();
      unlisten();
      renderIndex(indexRoot, null);
      panel.replaceChildren();
    },
  };
}
