import { api, errorText, type LlmServer, type LlmTask } from '../api';
import { el, errorLine, setError } from '../dom';
import { t } from '../i18n';
import type { SettingsPage } from './app';
import { field, parseIntInRange, textInput } from './controls';
import { createServerList } from './llm-servers';
import { createTaskSection } from './llm-task';

const BUDGET_MIN = 5000;
const BUDGET_MAX = 200000;

/** The ids of all accounts, from a fresh status list. */
async function allAccountIds(): Promise<number[]> {
  return (await api.getStatus()).map((a) => a.account_id);
}

/**
 * The app-wide „Sprachmodelle“ page: the OpenAI-compatible servers, and the server and model of
 * each task (writing style, spam decision). One persistent element, so typed values survive a
 * switch of the settings page. `accountIds` names the accounts whose spam filter decides about
 * the notice under the spam decision.
 */
export function createLlmSettings(accountIds: () => Promise<number[]> = allAccountIds): SettingsPage {
  let disposed = false;
  let loaded = false;
  let servers: LlmServer[] = [];
  /** The saved server of each task. */
  const saved: Record<LlmTask, number | null> = { style: null, spam: null };

  const root = el('div', 'settings');
  const loadError = errorLine();

  /** The server a task saved, when it is not private. */
  function isPublic(task: LlmTask): boolean {
    const s = servers.find((x) => x.id === saved[task]);
    return !!s && !s.private;
  }

  // The style generator sends excerpts of sent mail to its server.
  const styleNotice = el('p', 'warning style-notice', t('llm.warning'));
  styleNotice.hidden = true;
  // The spam server is not private and the filter is on for a mailbox: mail content goes there.
  const spamNotice = el('p', 'warning spam-notice', t('llm.spam_notice'));
  spamNotice.hidden = true;

  async function reload(): Promise<void> {
    try {
      const list = await api.listLlmServers();
      if (disposed) return;
      applyServers(list);
      serverList.set(list);
    } catch (e) {
      if (!disposed) setError(loadError, errorText(e));
    }
  }

  const serverList = createServerList({
    reload,
    onChange: (list) => applyServers(list),
  });

  const budget = textInput('number');
  budget.min = String(BUDGET_MIN);
  budget.max = String(BUDGET_MAX);
  const budgetError = errorLine();
  const budgetSaved = el('p', 'llm-result');
  budgetSaved.hidden = true;
  const budgetField = el('div');
  budgetField.append(field(t('llm.budget'), budget, 'set-llm-budget'), budgetSaved, budgetError);
  budget.addEventListener('input', () => {
    budgetSaved.hidden = true;
  });
  budget.addEventListener('change', () => {
    const chars = parseIntInRange(budget.value, BUDGET_MIN, BUDGET_MAX);
    if (chars === null) {
      setError(budgetError, t('llm.budget_error', { min: BUDGET_MIN, max: BUDGET_MAX }));
      return;
    }
    setError(budgetError, null);
    void (async () => {
      try {
        await api.setStyleCharBudget(chars);
        if (disposed) return;
        budgetSaved.textContent = t('llm.saved');
        budgetSaved.hidden = false;
      } catch (e) {
        if (!disposed) setError(budgetError, errorText(e));
      }
    })();
  });

  const taskSaved = (task: LlmTask) => (serverId: number | null): void => {
    saved[task] = serverId;
    syncNotices();
    // Which tasks use which server changed.
    void reload();
  };
  const style = createTaskSection({
    task: 'style', title: t('llm.task_style'), hint: t('llm.task_style_hint'),
    before: [styleNotice], after: [budgetField], onSaved: taskSaved('style'),
  });
  const spam = createTaskSection({
    task: 'spam', title: t('llm.task_spam'), hint: t('llm.task_spam_hint'),
    before: [spamNotice], onSaved: taskSaved('spam'),
  });
  root.append(loadError, serverList.root, style.root, spam.root);

  function applyServers(list: LlmServer[]): void {
    servers = list;
    style.setServers(list);
    spam.setServers(list);
    syncNotices();
  }

  function syncNotices(): void {
    styleNotice.hidden = !isPublic('style');
    void checkSpamNotice();
  }

  let spamCheck = 0;
  /**
   * Shows the spam notice when the spam server is not private and the filter is on for any
   * account. Only then are the accounts asked. A privacy warning must not fail silent: when no
   * account could be asked at all, the notice shows.
   */
  async function checkSpamNotice(): Promise<void> {
    const mine = ++spamCheck;
    if (!isPublic('spam')) {
      spamNotice.hidden = true;
      return;
    }
    let on: boolean;
    try {
      const ids = await accountIds();
      const answers = await Promise.allSettled(ids.map((id) => api.getSpamSettings(id)));
      const known = answers.flatMap((a) => (a.status === 'fulfilled' ? [a.value] : []));
      on = known.some((s) => s.enabled) || (ids.length > 0 && known.length === 0);
    } catch {
      on = true;
    }
    if (!disposed && mine === spamCheck) spamNotice.hidden = !on;
  }

  let loading = false;
  async function load(): Promise<void> {
    if (loading || loaded) return;
    loading = true;
    try {
      const [list, tasks] = await Promise.all([api.listLlmServers(), api.getLlmTasks()]);
      if (disposed) return;
      setError(loadError, null);
      saved.style = tasks.style?.server_id ?? null;
      saved.spam = tasks.spam?.server_id ?? null;
      applyServers(list);
      serverList.set(list);
      style.load(tasks.style);
      spam.load(tasks.spam);
      budget.value = String(tasks.char_budget);
      loaded = true;
    } catch (e) {
      if (!disposed) setError(loadError, errorText(e));
    } finally {
      loading = false;
    }
  }
  void load();

  return {
    root,
    dispose() {
      disposed = true;
      serverList.dispose();
      style.dispose();
      spam.dispose();
    },
    // The filter may have been switched on another page meanwhile.
    shown() {
      if (disposed) return;
      // A failed first load is tried again.
      if (!loaded) void load();
      else void checkSpamNotice();
    },
    hidden() {
      serverList.clearKeys();
    },
  };
}
