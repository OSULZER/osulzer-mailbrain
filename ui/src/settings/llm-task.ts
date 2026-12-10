import { api, errorText, type LlmServer, type LlmTask, type LlmTaskView } from '../api';
import { button, el, errorLine, setError } from '../dom';
import { messageText, t } from '../i18n';
import { field, section, switchControl, textInput } from './controls';

export interface TaskSectionOptions {
  task: LlmTask;
  title: string;
  hint: string;
  /** Elements shown right under the hint (a notice). */
  before?: HTMLElement[];
  /** Elements shown after the thinking switch (the character budget). */
  after?: HTMLElement[];
  /** The assignment was saved; `serverId` is `null` when the task was cleared. */
  onSaved: (serverId: number | null) => void;
}

export interface TaskSection {
  root: HTMLElement;
  setServers(servers: LlmServer[]): void;
  /** Shows the stored assignment and loads the model suggestions of its server. */
  load(view: LlmTaskView | null): void;
  dispose(): void;
}

/**
 * One task of the language model page: the server (or none), the model with the server's models
 * as suggestions, the no-thinking switch and a test button. A change of server, model (on
 * `change`, not per keystroke) or switch saves the assignment; without a model nothing is
 * saved yet. Texts from the server (model names) reach the DOM as text.
 */
export function createTaskSection(opts: TaskSectionOptions): TaskSection {
  const { task } = opts;
  const id = (suffix: string) => `set-llm-${task}-${suffix}`;
  let disposed = false;

  const sec = section(opts.title, id('title'));
  sec.id = id('section');

  const server = el('select');
  const model = textInput();
  const models = el('datalist');
  models.id = id('models');
  model.setAttribute('list', models.id);
  const noThinking = switchControl(id('no-thinking'), t('llm.no_thinking'));
  // Shown while a server is chosen and the model is still missing: not an error, the model
  // completes the assignment.
  const needModel = el('p', 'muted', messageText({ code: 'llm_need_model' }));
  needModel.id = id('need-model');
  needModel.hidden = true;
  const test = button(t('llm.test'));
  const result = el('p', 'llm-result');
  result.hidden = true;
  const err = errorLine();
  const actions = el('div', 'actions');
  actions.append(test);
  sec.append(
    el('p', 'muted', opts.hint), ...(opts.before ?? []),
    field(t('llm.task_server'), server, id('server')),
    field(t('llm.task_model'), model, id('model')), needModel, models,
    noThinking, el('p', 'muted', t('llm.no_thinking_hint')),
    ...(opts.after ?? []),
    actions, result, err,
  );

  function chosen(): number | null {
    const n = Number(server.value);
    return server.value === '' || !Number.isInteger(n) ? null : n;
  }

  function syncTest(): void {
    test.disabled = chosen() === null;
  }

  function syncNeedModel(): void {
    needModel.hidden = chosen() === null || model.value.trim() !== '';
  }
  syncTest();

  function showResult(text: string | null): void {
    result.textContent = text ?? '';
    result.hidden = !text;
  }

  let modelCalls = 0;
  async function loadModels(serverId: number): Promise<void> {
    const mine = ++modelCalls;
    try {
      const ids = await api.listLlmServerModels(serverId);
      if (disposed || mine !== modelCalls) return;
      models.replaceChildren(...ids.map((m) => {
        const o = el('option');
        o.value = m;
        return o;
      }));
    } catch (e) {
      if (disposed || mine !== modelCalls) return;
      models.replaceChildren();
      setError(err, errorText(e));
    }
  }

  // Saves run one after the other and read the fields when they start, so the last state wins.
  let queue: Promise<void> = Promise.resolve();
  function save(): void {
    queue = queue.then(async () => {
      if (disposed) return;
      const serverId = chosen();
      const name = model.value.trim();
      // A server without a model is not saved yet; the model completes it.
      if (serverId !== null && name === '') return;
      try {
        await api.setLlmTask(task, serverId, serverId === null ? null : name, serverId !== null && noThinking.checked);
        if (disposed) return;
        setError(err, null);
        opts.onSaved(serverId);
      } catch (e) {
        if (!disposed) setError(err, errorText(e));
      }
    });
  }

  server.addEventListener('change', () => {
    const serverId = chosen();
    syncTest();
    setError(err, null);
    showResult(null);
    modelCalls++;
    models.replaceChildren();
    // The old model name usually does not exist on another server, so it goes; nothing is
    // saved until a model is given and the stored assignment stays what it was.
    model.value = '';
    if (serverId === null) {
      noThinking.checked = false;
    } else {
      void loadModels(serverId);
    }
    syncNeedModel();
    save();
  });
  model.addEventListener('input', syncNeedModel);
  model.addEventListener('change', () => {
    syncNeedModel();
    save();
  });
  noThinking.addEventListener('change', save);

  test.addEventListener('click', () => {
    const serverId = chosen();
    if (serverId === null || test.disabled) return;
    test.disabled = true;
    setError(err, null);
    showResult(null);
    void (async () => {
      try {
        const answer = await api.testLlmServer(serverId, model.value.trim() || null, task);
        if (!disposed) showResult(messageText(answer));
      } catch (e) {
        if (!disposed) setError(err, errorText(e));
      } finally {
        if (!disposed) syncTest();
      }
    })();
  });

  return {
    root: sec,
    setServers(servers) {
      const current = server.value;
      const none = el('option', undefined, t('llm.task_none'));
      none.value = '';
      server.replaceChildren(none, ...servers.map((s) => {
        const o = el('option', undefined, s.name);
        o.value = String(s.id);
        return o;
      }));
      server.value = servers.some((s) => String(s.id) === current) ? current : '';
      syncTest();
      syncNeedModel();
    },
    load(view) {
      server.value = view !== null && [...server.options].some((o) => o.value === String(view.server_id))
        ? String(view.server_id) : '';
      model.value = view?.model ?? '';
      noThinking.checked = view?.no_thinking ?? false;
      syncTest();
      syncNeedModel();
      const serverId = chosen();
      if (serverId !== null) void loadModels(serverId);
    },
    dispose() { disposed = true; },
  };
}
