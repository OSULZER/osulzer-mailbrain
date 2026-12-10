import { api, errorText, type ActivityEntry, type ActivityKind } from './api';
import { button, el, errorLine, formatDateTime, setError, subscribe } from './dom';
import { messageText, t } from './i18n';

type Filter = 'all' | ActivityKind;

function filters(): { id: Filter; label: string }[] {
  return [
    { id: 'all', label: t('activity.filter_all') },
    { id: 'read', label: t('activity.kind_read') },
    { id: 'write', label: t('activity.kind_write') },
  ];
}

/** Page size of the backend's activity list (`ACTIVITY_PAGE` in src-tauri/src/commands.rs). */
const PAGE_SIZE = 100;

function kindOf(filter: Filter): ActivityKind | undefined {
  return filter === 'all' ? undefined : filter;
}

/** The user's own actions are logged with the empty client name, which no client can have (earlier rows say "Benutzer"); shown in the window's language. */
export function clientName(e: ActivityEntry): string {
  return e.client_name === '' || e.client_name === 'Benutzer' ? t('activity.client_user') : e.client_name;
}

/** An action of an agent: not the user's own (empty or legacy "Benutzer") and not the app's own ("Mailbrain"). */
export function isAgentAction(e: ActivityEntry): boolean {
  return e.client_name !== '' && e.client_name !== 'Benutzer' && e.client_name !== 'Mailbrain';
}

/** The entry offers "Undo": a write that is not undone yet and that the backend still can revert. */
export function isUndoable(e: ActivityEntry): boolean {
  return e.kind === 'write' && !e.undone && e.undo_available;
}

/** The tool name of the app's own spam filter rows. */
const SPAM_FILTER_TOOL = 'spam_filter';

/** A move of the spam filter. */
function isSpamFilter(e: ActivityEntry): boolean {
  return e.tool === SPAM_FILTER_TOOL;
}

/** What a spam filter row stores about the mail, which is no longer in the local store. */
interface SpamParams {
  from: string | null;
  subject: string | null;
  reason: string | null;
  /** The 0 to 100 rating of the model, when there is one. */
  score: number | null;
}

function spamParams(e: ActivityEntry): SpamParams {
  let raw: unknown;
  try {
    raw = JSON.parse(e.params_json);
  } catch {
    raw = null;
  }
  const obj = typeof raw === 'object' && raw !== null ? raw as Record<string, unknown> : {};
  const text = (v: unknown): string | null => (typeof v === 'string' && v !== '' ? v : null);
  const score = typeof obj.score === 'number' && Number.isFinite(obj.score) ? obj.score : null;
  return { from: text(obj.from), subject: text(obj.subject), reason: text(obj.reason), score };
}

/** The score and the reason of a filter row as one line: `92 % – reason`; the reason alone says so. */
function spamVerdict(p: SpamParams): string | null {
  if (p.score !== null) {
    return p.reason ? t('activity.spam_score', { score: p.score, reason: p.reason }) : t('activity.spam_score_only', { score: p.score });
  }
  return p.reason ? t('activity.spam_reason', { reason: p.reason }) : null;
}

function senderAndSubject(e: ActivityEntry): string | null {
  const p = isSpamFilter(e) ? spamParams(e) : null;
  const parts = [p?.from ?? e.message_from, p?.subject ?? e.message_subject].filter((s): s is string => !!s);
  return parts.length > 0 ? parts.join(' – ') : null;
}

/**
 * The activity log: newest first, filterable, paged with `before_id`. Mail-derived strings only
 * ever reach the DOM through `textContent`. Returns the dispose function for the page.
 * `onNewest` gets the id of the newest entry whenever the unfiltered list was loaded (the page
 * marks the activity up to it as seen).
 */
export function mountActivity(panel: HTMLElement, onNewest?: (id: number) => void): () => void {
  let filter: Filter = 'all';
  let entries: ActivityEntry[] = [];
  let hasMore = false;
  // Rendered rows by entry id; a row is reused while its signature stays the same.
  const rows = new Map<number, { li: HTMLElement; sig: string }>();
  // The entry whose undo confirmation is open.
  let confirmUndo: number | null = null;
  // Undos in flight: their confirm button stays disabled, also after a reload.
  const undoing = new Set<number>();
  let disposed = false;
  // Answers of superseded requests are dropped.
  let listSeq = 0;
  let mailSeq = 0;

  const filterBar = el('div', 'filter');
  filterBar.setAttribute('role', 'group');
  filterBar.setAttribute('aria-label', t('activity.filter'));
  const filterButtons = new Map<Filter, HTMLButtonElement>();
  for (const f of filters()) {
    const b = button(f.label, 'filter-button');
    b.addEventListener('click', () => {
      if (f.id === filter) return;
      filter = f.id;
      syncFilter();
      void reload();
    });
    filterButtons.set(f.id, b);
    filterBar.append(b);
  }
  function syncFilter(): void {
    for (const [id, b] of filterButtons) b.setAttribute('aria-pressed', String(id === filter));
  }
  syncFilter();

  const listError = errorLine();
  const list = el('ul', 'entries');
  const empty = el('p', 'muted');
  const more = button(t('activity.more'));
  const mailRoot = el('div');
  panel.classList.add('page-stack');
  panel.append(filterBar, listError, mailRoot, empty, list, more);

  function renderEntry(e: ActivityEntry): HTMLElement {
    const li = el('li', `entry ${e.kind}${e.ok ? '' : ' failed'}`);
    const spam = isSpamFilter(e);
    // A mail the spam filter moved is gone locally: its row opens nothing.
    const opens = e.message_id !== null && !spam;
    const body = opens ? button('', 'entry-open') : el('div', 'entry-body');

    const head = el('span', 'entry-head');
    head.append(
      el('span', 'entry-time', formatDateTime(e.ts)),
      el('span', 'entry-client', clientName(e)),
      el('span', 'entry-tool', e.tool),
      el('span', 'entry-kind', e.kind === 'write' ? t('activity.kind_write') : t('activity.kind_read')),
    );
    body.append(head);
    const mail = senderAndSubject(e);
    if (mail) body.append(el('span', 'entry-mail', mail));
    const verdict = spam ? spamVerdict(spamParams(e)) : null;
    if (verdict) body.append(el('span', 'entry-reason', verdict));
    body.append(el('span', 'entry-result', messageText(e.result)));
    li.append(body);

    if (opens && e.message_id !== null) {
      const messageId = e.message_id;
      body.addEventListener('click', () => void openMail(messageId));
    }

    if (e.kind === 'write' && e.undone) {
      li.append(el('p', 'entry-undone muted', t('activity.undone')));
    } else if (isUndoable(e)) {
      li.append(undoControls(e));
    } else if (spam && e.ok) {
      // Past the undo window the mail stays where the filter put it.
      li.append(el('p', 'entry-undone muted', t('activity.in_spam_folder')));
    }
    return li;
  }

  function undoControls(e: ActivityEntry): HTMLElement {
    const box = el('div', 'entry-undo');
    const spam = isSpamFilter(e);
    if (confirmUndo !== e.id) {
      const b = button(spam ? t('activity.not_spam') : t('activity.undo'));
      b.addEventListener('click', () => {
        confirmUndo = e.id;
        setError(listError, null);
        render();
      });
      box.append(b);
      return box;
    }
    const yes = button(spam ? t('activity.not_spam_yes') : t('activity.undo_yes'), 'primary');
    const no = button(t('common.cancel'));
    no.addEventListener('click', () => {
      confirmUndo = null;
      render();
    });
    yes.disabled = undoing.has(e.id);
    yes.addEventListener('click', () => void undo(e.id));
    const actions = el('div', 'actions');
    actions.append(yes, no);
    box.setAttribute('role', 'group');
    box.setAttribute('aria-label', t('activity.undo_confirm_label'));
    box.append(el('p', undefined, spam ? t('activity.not_spam_ask') : t('activity.undo_ask')), actions);
    return box;
  }

  /** The undo succeeded: mark the entry locally, whatever the following reload brings. */
  function markUndone(id: number): void {
    entries = entries.map((e) => (e.id === id ? { ...e, undone: true, undo_available: false } : e));
  }

  async function undo(id: number): Promise<void> {
    if (undoing.has(id)) return;
    undoing.add(id);
    render();
    try {
      await api.undoAction(id);
      if (disposed) return;
      confirmUndo = null;
      setError(listError, null);
      markUndone(id);
      // Shown at once: a failing reload must not leave the confirmation of a finished undo.
      render();
      await reload(true);
    } catch (e) {
      if (disposed) return;
      confirmUndo = null;
      setError(listError, errorText(e));
      render();
    } finally {
      undoing.delete(id);
    }
  }

  function signature(e: ActivityEntry): string {
    return JSON.stringify([e, confirmUndo === e.id, undoing.has(e.id)]);
  }

  /** Keyed render: unchanged rows keep their node (and its focus); only new or changed rows are built. */
  function render(): void {
    const wanted = new Map<number, { li: HTMLElement; sig: string }>();
    for (const e of entries) {
      const sig = signature(e);
      const old = rows.get(e.id);
      wanted.set(e.id, old && old.sig === sig ? old : { li: renderEntry(e), sig });
    }
    for (const [id, row] of rows) {
      if (wanted.get(id)?.li !== row.li) row.li.remove();
    }
    rows.clear();
    let cursor: ChildNode | null = list.firstChild;
    for (const e of entries) {
      const row = wanted.get(e.id)!;
      rows.set(e.id, row);
      if (row.li === cursor) cursor = cursor.nextSibling;
      else list.insertBefore(row.li, cursor);
    }
    empty.textContent = filter === 'all' ? t('activity.empty') : t('activity.empty_filter');
    empty.hidden = entries.length > 0;
    more.hidden = !hasMore || entries.length === 0;
  }

  /**
   * Merges the newest page into the loaded entries: known ids are replaced, new ones added, older ones stay.
   * A full page that does not reach the loaded entries replaces them: entries between the two would
   * otherwise never be shown, and the log must not have a silent gap.
   */
  function mergeNewest(page: ActivityEntry[]): void {
    const newestLoaded = entries[0];
    const oldestFetched = page[page.length - 1];
    if (page.length === PAGE_SIZE && newestLoaded && oldestFetched && oldestFetched.id > newestLoaded.id) {
      entries = page;
      hasMore = page.length === PAGE_SIZE;
      return;
    }
    const byId = new Map(entries.map((e) => [e.id, e]));
    for (const e of page) byId.set(e.id, e);
    if (entries.length === 0) hasMore = page.length === PAGE_SIZE;
    entries = [...byId.values()].sort((a, b) => b.id - a.id);
  }

  /** `merge` keeps the loaded pages (events, undo); otherwise the list is replaced (start, filter change). */
  async function reload(merge = false): Promise<void> {
    const seq = ++listSeq;
    try {
      const page = await api.listActivity(kindOf(filter));
      if (disposed || seq !== listSeq) return;
      if (merge) {
        mergeNewest(page);
      } else {
        entries = page;
        hasMore = page.length === PAGE_SIZE;
      }
      setError(listError, null);
      render();
      if (filter === 'all' && entries[0]) onNewest?.(entries[0].id);
    } catch (e) {
      if (disposed || seq !== listSeq) return;
      setError(listError, errorText(e));
    }
  }

  async function loadMore(): Promise<void> {
    const last = entries[entries.length - 1];
    if (!last) return;
    const seq = ++listSeq;
    more.disabled = true;
    try {
      const page = await api.listActivity(kindOf(filter), last.id);
      if (disposed || seq !== listSeq) return;
      entries = entries.concat(page);
      hasMore = page.length === PAGE_SIZE;
      setError(listError, null);
      render();
    } catch (e) {
      if (disposed || seq !== listSeq) return;
      setError(listError, errorText(e));
    } finally {
      more.disabled = false;
    }
  }
  more.addEventListener('click', () => void loadMore());

  async function openMail(messageId: number): Promise<void> {
    const seq = ++mailSeq;
    const box = el('section', 'mail-panel');
    const close = button(t('activity.close'));
    close.addEventListener('click', () => {
      mailSeq++;
      mailRoot.replaceChildren();
    });
    const err = errorLine();
    box.append(close, err);
    mailRoot.replaceChildren(box);
    try {
      const mail = await api.getMessageView(messageId);
      if (disposed || seq !== mailSeq) return;
      const meta = [
        mail.from ? t('activity.from', { from: mail.from }) : null,
        mail.date !== null ? formatDateTime(mail.date) : null,
      ].filter((l): l is string => l !== null).join(' · ');
      box.append(
        el('h3', undefined, mail.subject ?? t('activity.no_subject')),
        el('p', 'muted', meta),
        el('pre', 'mail-text', mail.text),
      );
    } catch (e) {
      if (disposed || seq !== mailSeq) return;
      setError(err, errorText(e));
    }
  }

  const unlisten = subscribe(
    api.onActivity(() => {
      if (!disposed) void reload(true);
    }),
  );
  void reload();

  return () => {
    disposed = true;
    unlisten();
    panel.replaceChildren();
  };
}
