import { api, errorText, type LlmSettings } from '../api';
import { button, el, errorLine, setError } from '../dom';
import { messageText, t } from '../i18n';
import type { SettingsPage } from './app';
import { field, parseIntInRange, section, submitButton, switchControl, textInput } from './controls';

const BUDGET_MIN = 5000;
const BUDGET_MAX = 200000;
/** The list entry that switches back to the text field. */
const OTHER_MODEL = '__other__';

/** The ids of all accounts, from a fresh status list. */
async function allAccountIds(): Promise<number[]> {
  return (await api.getStatus()).map((a) => a.account_id);
}

/**
 * The app-wide „Sprachmodell“ page: the OpenAI-compatible endpoint used to write style guides
 * and to check mail for spam. One persistent element, so typed values survive a switch of the
 * settings page. `accountIds` names the accounts whose spam filter decides about the notice.
 */
export function createLlmSettings(accountIds: () => Promise<number[]> = allAccountIds): SettingsPage {
  let disposed = false;
  // The sending buttons wait for the first load and run one at a time, so answers arrive in order.
  let busy = false;

  const root = el('div', 'settings');
  const loadError = errorLine();
  const sec = section(t('settings.nav_llm'), 'set-llm-title');
  root.append(loadError, sec);

  const form = el('form', 'settings-form');
  form.noValidate = true;
  const url = textInput('url');
  url.placeholder = 'http://192.168.0.10:1234';
  const warning = el('p', 'warning', t('llm.warning'));
  warning.hidden = true;
  // The saved endpoint is not private and the spam filter is on for a mailbox: mail content goes there.
  const spamNotice = el('p', 'warning spam-notice', t('llm.spam_notice'));
  spamNotice.hidden = true;
  let spamCheck = 0;
  /** The saved endpoint is set and not private. */
  let savedPublic = false;
  // The model is typed, or picked from the list „Modelle laden“ brings; the text field stays
  // the value that is saved.
  const model = textInput();
  model.id = 'set-llm-model';
  const modelSelect = el('select');
  modelSelect.id = 'set-llm-model-select';
  modelSelect.hidden = true;
  const modelLabel = el('label', undefined, t('llm.model'));
  modelLabel.htmlFor = model.id;
  const modelField = el('div', 'field');
  modelField.append(modelLabel, modelSelect, model);
  const loadModels = button(t('llm.load_models'));
  const key = textInput('password');
  key.autocomplete = 'new-password';
  const removeKey = button(t('llm.remove_key'));
  const budget = textInput('number');
  budget.min = String(BUDGET_MIN);
  budget.max = String(BUDGET_MAX);
  const noThinking = switchControl('set-llm-no-thinking', t('llm.no_thinking'));
  const save = submitButton(t('common.save'));
  const test = button(t('llm.test'));
  const err = errorLine();
  const result = el('p', 'llm-result');
  result.hidden = true;

  const modelRow = el('div', 'actions');
  modelRow.append(loadModels);
  const keyRow = el('div', 'actions');
  keyRow.append(removeKey);
  const actions = el('div', 'actions');
  actions.append(save, test);
  form.append(
    field(t('llm.base_url'), url, 'set-llm-url'), warning, spamNotice,
    modelField, modelRow,
    field(t('llm.api_key'), key, 'set-llm-key'), keyRow,
    field(t('llm.budget'), budget, 'set-llm-budget'),
    noThinking,
    el('p', 'muted', t('llm.no_thinking_hint')),
    actions,
    el('p', 'muted', t('llm.general_hint')),
  );
  sec.append(form, result, err);

  const fields = [url, model, modelSelect, key, budget, noThinking];
  /** The buttons that send something; they wait for the first load, so untouched fields are never sent empty. */
  const senders = [save, test, loadModels, removeKey];
  /** The first load answered or failed. */
  let loaded = false;
  function setBusy(b: boolean): void {
    busy = b;
    for (const c of fields) c.disabled = b;
    for (const c of senders) c.disabled = b || !loaded;
    removeKey.hidden = !hasKey;
  }
  let hasKey = false;
  setBusy(false);

  /**
   * The controls the user changed before the first load answered; the load leaves them as typed.
   * The model list only appears after the load, so a picked model needs no tracking.
   */
  const touched = new WeakSet<HTMLElement>();
  function trackTouch(control: HTMLElement): void {
    for (const type of ['input', 'change']) control.addEventListener(type, () => touched.add(control));
  }
  trackTouch(url);
  trackTouch(model);
  trackTouch(budget);
  trackTouch(noThinking);

  /**
   * Shows the saved state. `'untouched'` also sets URL, model, budget and the thinking switch,
   * but only where the user has not changed them; `'none'` leaves typed values alone. Only a
   * successful answer fills, so it also clears the error of a failed first load.
   */
  function fill(s: LlmSettings, mode: 'untouched' | 'none'): void {
    setError(loadError, null);
    hasKey = s.has_api_key;
    key.placeholder = s.has_api_key ? t('llm.key_saved') : '';
    removeKey.hidden = !hasKey;
    if (mode === 'untouched') {
      if (!touched.has(url)) url.value = s.base_url ?? '';
      if (!touched.has(model)) model.value = s.model ?? '';
      if (!touched.has(budget)) budget.value = String(s.char_budget);
      if (!touched.has(noThinking)) noThinking.checked = s.no_thinking;
    }
    warning.hidden = s.is_private || !s.base_url;
    savedPublic = !s.is_private && !!s.base_url;
    void checkSpamNotice();
  }

  /**
   * Shows the spam notice for a saved endpoint that is not private when the filter is on for any
   * account. Only then are the accounts asked. A privacy warning must not fail silent: when no
   * account could be asked at all, the notice shows.
   */
  async function checkSpamNotice(): Promise<void> {
    const mine = ++spamCheck;
    if (!savedPublic) {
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

  /** Switches the model field to the list; a saved model the server does not list stays in it. */
  function showModelList(ids: string[]): void {
    const current = model.value.trim();
    const option = (value: string, text: string): HTMLOptionElement => {
      const o = el('option', undefined, text);
      o.value = value;
      return o;
    };
    const options = ids.map((id) => option(id, id));
    if (current && !ids.includes(current)) options.unshift(option(current, t('llm.not_in_list', { model: current })));
    if (!current) {
      const pick = option('', t('llm.pick_model'));
      pick.disabled = true;
      options.unshift(pick);
    }
    options.push(option(OTHER_MODEL, t('llm.other_model')));
    modelSelect.replaceChildren(...options);
    modelSelect.value = current;
    modelSelect.hidden = false;
    model.hidden = true;
    modelLabel.htmlFor = modelSelect.id;
  }

  function showModelInput(): void {
    modelSelect.hidden = true;
    model.hidden = false;
    modelLabel.htmlFor = model.id;
  }

  modelSelect.addEventListener('change', () => {
    if (modelSelect.value === OTHER_MODEL) {
      showModelInput();
      model.focus();
      return;
    }
    model.value = modelSelect.value;
  });

  function show(text: string | null, isError: boolean): void {
    setError(err, isError ? text : null);
    result.textContent = isError ? '' : (text ?? '');
    result.hidden = isError || !text;
  }

  /** Runs one step; failures land in the error line, and `false` stops a chain. */
  async function step<T>(call: () => Promise<T>): Promise<{ ok: true; value: T } | { ok: false }> {
    try {
      const value = await call();
      return disposed ? { ok: false } : { ok: true, value };
    } catch (e) {
      if (!disposed) show(errorText(e), true);
      return { ok: false };
    }
  }

  /** Saves the form: settings first, then a typed key. Returns whether everything was saved. */
  async function saveAll(): Promise<boolean> {
    const chars = parseIntInRange(budget.value, BUDGET_MIN, BUDGET_MAX);
    if (chars === null) {
      show(t('llm.budget_error', { min: BUDGET_MIN, max: BUDGET_MAX }), true);
      return false;
    }
    const base = url.value.trim();
    const name = model.value.trim();
    const saved = await step(() => api.setLlmSettings(base === '' ? null : base, name === '' ? null : name, chars, noThinking.checked));
    if (!saved.ok) return false;
    fill(saved.value, 'none');
    const typed = key.value;
    if (typed !== '') {
      const withKey = await step(() => api.setLlmApiKey(typed));
      if (!withKey.ok) return false;
      key.value = '';
      fill(withKey.value, 'none');
    }
    return true;
  }

  async function guarded(work: () => Promise<void>): Promise<void> {
    if (busy || !loaded) return;
    show(null, false);
    setBusy(true);
    try {
      await work();
    } finally {
      if (!disposed) setBusy(false);
    }
  }

  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    void guarded(async () => {
      if (await saveAll()) show(t('llm.saved'), false);
    });
  });

  removeKey.addEventListener('click', () => {
    void guarded(async () => {
      const r = await step(() => api.setLlmApiKey(null));
      if (r.ok) {
        key.value = '';
        fill(r.value, 'none');
      }
    });
  });

  loadModels.addEventListener('click', () => {
    void guarded(async () => {
      if (!(await saveAll())) return;
      const r = await step(() => api.listLlmModels());
      if (!r.ok) return;
      if (r.value.length === 0) {
        showModelInput();
        show(t('llm.no_models'), false);
      } else {
        showModelList(r.value);
      }
    });
  });

  test.addEventListener('click', () => {
    void guarded(async () => {
      if (!(await saveAll())) return;
      const r = await step(() => api.testLlmEndpoint());
      if (r.ok) show(messageText(r.value), false);
    });
  });

  // Keep the warning in step with what is typed; the backend decides again after saving.
  url.addEventListener('input', () => {
    if (url.value.trim() === '') warning.hidden = true;
  });

  void (async () => {
    try {
      const s = await api.getLlmSettings();
      if (!disposed) fill(s, 'untouched');
    } catch (e) {
      if (!disposed) setError(loadError, errorText(e));
    } finally {
      if (!disposed) {
        loaded = true;
        setBusy(busy);
      }
    }
  })();

  return {
    root,
    dispose() { disposed = true; },
    // The filter may have been switched on another page meanwhile.
    shown() {
      if (loaded && !disposed) void checkSpamNotice();
    },
  };
}
