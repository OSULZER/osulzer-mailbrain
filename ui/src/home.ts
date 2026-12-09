import { api, errorText, type AccountStatus, type ActivityEntry } from './api';
import { clientName, isAgentAction, isUndoable } from './activity';
import { createBridgeBox } from './bridge';
import { button, el, errorLine, formatDateTime, setError, subscribe } from './dom';
import { mailCount } from './format';
import { messageText, t } from './i18n';
import { isIndeterminate, lastSyncLabel, mountStatus, progressPercent, stateLabel } from './status';

export interface HomeActions {
  /** An account was removed in the details. */
  onChanged(): void;
  /** "+ Add agent": opens the Agents page. */
  onAddAgent(): void;
  /** "All": opens the Activity page. */
  onOpenActivity(): void;
}

export interface Home {
  /** A fresh status snapshot for the account cards and the details. */
  update(accounts: AccountStatus[]): void;
  dispose(): void;
}

/** How many agent actions the overview lists. */
export const LATEST_COUNT = 3;

type Tone = 'success' | 'brand' | 'danger';

/** The badge of an account: up to date, indexing with its percentage, or the failed state. */
export function accountBadge(s: AccountStatus): { text: string; tone: Tone } {
  if (s.sync_state === 'error' || s.sync_state === 'auth_failed') return { text: stateLabel(s), tone: 'danger' };
  if (s.sync_state === 'syncing') {
    return isIndeterminate(s)
      ? { text: stateLabel(s), tone: 'brand' }
      : { text: t('home.badge_indexing', { n: progressPercent(s) }), tone: 'brand' };
  }
  return { text: stateLabel(s), tone: 'success' };
}

/** Unix seconds of the local midnight that starts the day of `now`. */
export function localMidnight(now: Date = new Date()): number {
  return Math.floor(new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime() / 1000);
}

/** Milliseconds from `now` to the next local midnight. */
function msToNextMidnight(now: Date = new Date()): number {
  return new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1).getTime() - now.getTime();
}

/** `spamMoved`: today's spam filter moves; `undefined` when the filter is off for the account. */
function accountCard(s: AccountStatus, spamMoved: number | undefined): HTMLElement {
  const card = el('article', 'card overview-account');
  const head = el('div', 'card-header');
  const title = el('h2', undefined, s.address);
  title.id = `overview-account-${s.account_id}`;
  card.setAttribute('aria-labelledby', title.id);
  const badge = accountBadge(s);
  // wa-badge: the text is the visible label, the variant gives the colour.
  const tag = el('wa-badge', undefined, badge.text);
  tag.setAttribute('variant', badge.tone);
  head.append(title, tag);

  const counts = [mailCount(s.total_messages)];
  if (s.attachments_total > 0) counts.push(t('home.attachments', { n: s.attachments_total }));
  counts.push(t('home.fetched', { when: lastSyncLabel(s, Math.floor(Date.now() / 1000)) }));
  const meta = el('p', 'muted', counts.join(' · '));

  const bar = el('wa-progress-bar');
  bar.setAttribute('label', t('status.progress_aria', { address: s.address }));
  // Indeterminate while the mailbox is not counted yet.
  if (isIndeterminate(s)) bar.setAttribute('indeterminate', '');
  else bar.setAttribute('value', String(progressPercent(s)));
  card.append(head, meta);
  if (spamMoved !== undefined) card.append(el('p', 'muted home-spam', t('home.spam_today', { n: spamMoved })));
  card.append(bar);
  if (s.last_error && badge.tone === 'danger') {
    const err = el('p', 'error', messageText(s.last_error));
    err.setAttribute('role', 'alert');
    card.append(err);
  }
  return card;
}

/**
 * The overview page: one card per account, the latest agent actions, the way to connect an agent.
 * The sync, password, remove and index/thread controls of the former status page stay complete
 * in the collapsible details below.
 */
export function mountHome(root: HTMLElement, accounts: AccountStatus[], actions: HomeActions): Home {
  const home = el('div', 'home');
  let disposed = false;

  const accountsRoot = el('section', 'home-accounts');
  accountsRoot.setAttribute('aria-label', t('home.accounts'));

  // Latest agent actions.
  const latest = el('section', 'card home-latest');
  const latestHead = el('div', 'card-header');
  const all = button(t('home.latest_all'));
  latestHead.append(el('h2', undefined, t('home.latest')), all);
  all.addEventListener('click', () => actions.onOpenActivity());
  const latestList = el('ul', 'latest-list');
  const latestEmpty = el('p', 'muted', t('home.latest_none'));
  latestEmpty.hidden = true;
  const latestError = errorLine();
  latest.append(latestHead, latestList, latestEmpty, latestError);

  // Connect an agent.
  const connect = el('section', 'card home-connect');
  const bridge = createBridgeBox();
  const add = button(t('home.add_agent'), 'primary');
  add.addEventListener('click', () => actions.onAddAgent());
  const addRow = el('div', 'actions');
  addRow.append(add);
  connect.append(el('h2', undefined, t('home.connect')), bridge.root, addRow);

  const cols = el('div', 'home-cols');
  cols.append(latest, connect);

  // The controls of the former status page.
  const details = el('details', 'home-details');
  details.append(el('summary', undefined, t('home.details')));
  const status = el('section', 'home-status');
  status.setAttribute('aria-label', t('home.status'));
  details.append(status);

  home.append(accountsRoot, cols, details);
  root.append(home);

  const statusPanel = mountStatus(status, accounts, actions.onChanged);
  let shownAccounts = accounts;
  /** Today's spam filter moves per account with the filter on. */
  let spamToday = new Map<number, number>();
  const drawAccounts = (list: AccountStatus[]): void => {
    shownAccounts = list;
    accountsRoot.replaceChildren(...list.map((s) => accountCard(s, spamToday.get(s.account_id))));
  };
  drawAccounts(accounts);

  // --- spam filter counter ---
  let spamSeq = 0;
  let midnightTimer: ReturnType<typeof setTimeout> | undefined;

  /** Loads today's counts; a failed load keeps what the cards show. */
  async function loadSpamToday(): Promise<void> {
    const mine = ++spamSeq;
    try {
      const counts = await api.getSpamToday(localMidnight());
      if (disposed || mine !== spamSeq) return;
      spamToday = new Map(counts.map((c) => [c.account_id, c.moved]));
      drawAccounts(shownAccounts);
    } catch {
      // The counter is a convenience; the next event or the next day tries again.
    }
  }

  /** A new day starts the count again. */
  function scheduleMidnight(): void {
    midnightTimer = setTimeout(() => {
      if (disposed) return;
      void loadSpamToday();
      scheduleMidnight();
    }, msToNextMidnight() + 1000);
  }

  // --- latest actions ---
  let entries: ActivityEntry[] = [];
  let confirming: number | null = null;
  const undoing = new Set<number>();
  let seq = 0;

  function actionRow(e: ActivityEntry): HTMLElement {
    const li = el('li', 'latest-item');
    const body = el('div', 'latest-body');
    const mail = [e.message_from, e.message_subject].filter((p): p is string => !!p).join(' – ');
    body.append(
      el('span', 'latest-title', mail ? `${e.tool}: ${mail}` : e.tool),
      el('span', 'muted', `${clientName(e)} · ${formatDateTime(e.ts)}`),
    );
    li.append(body);
    if (isUndoable(e)) {
      if (confirming !== e.id) {
        const b = button(t('activity.undo'));
        b.addEventListener('click', () => {
          confirming = e.id;
          setError(latestError, null);
          drawLatest();
        });
        li.append(b);
      } else {
        const yes = button(t('activity.undo_yes'), 'primary');
        yes.disabled = undoing.has(e.id);
        yes.addEventListener('click', () => void undo(e.id));
        const no = button(t('common.cancel'));
        no.addEventListener('click', () => {
          confirming = null;
          drawLatest();
        });
        const box = el('div', 'latest-undo');
        box.setAttribute('role', 'group');
        box.setAttribute('aria-label', t('activity.undo_confirm_label'));
        box.append(el('span', undefined, t('activity.undo_ask')), yes, no);
        li.append(box);
      }
    }
    return li;
  }

  function drawLatest(): void {
    latestList.replaceChildren(...entries.map(actionRow));
    latestEmpty.hidden = entries.length > 0;
  }

  async function undo(id: number): Promise<void> {
    if (undoing.has(id)) return;
    undoing.add(id);
    drawLatest();
    try {
      await api.undoAction(id);
      confirming = null;
      setError(latestError, null);
    } catch (e) {
      confirming = null;
      if (!disposed) setError(latestError, errorText(e));
    } finally {
      undoing.delete(id);
    }
    if (!disposed) await loadLatest();
  }

  async function loadLatest(): Promise<void> {
    const mine = ++seq;
    try {
      const page = await api.listActivity();
      if (disposed || mine !== seq) return;
      entries = page.filter(isAgentAction).slice(0, LATEST_COUNT);
      drawLatest();
    } catch (e) {
      if (disposed || mine !== seq) return;
      setError(latestError, errorText(e));
    }
  }

  // --- bridge path ---
  api.getIndexStatus().then(
    (o) => {
      if (!disposed) bridge.set(o);
    },
    () => {
      // The Agents page shows the error; the box stays hidden until an index event arrives.
    },
  );

  const offActivity = subscribe(api.onActivity(() => {
    void loadLatest();
    // "Not spam" takes a move back.
    void loadSpamToday();
  }));
  const offIndex = subscribe(api.onIndex((o) => bridge.set(o)));
  const offSpam = subscribe(api.onSpamMoved(() => void loadSpamToday()));
  void loadLatest();
  void loadSpamToday();
  scheduleMidnight();

  return {
    update(list) {
      if (disposed) return;
      drawAccounts(list);
      statusPanel.update(list);
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      offActivity();
      offIndex();
      offSpam();
      clearTimeout(midnightTimer);
      statusPanel.dispose();
      home.remove();
    },
  };
}
