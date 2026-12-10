import { api, errorText, type LlmServer } from '../api';
import { button, el, errorLine, setError } from '../dom';
import { messageText, t } from '../i18n';
import { field, section, submitButton, textInput } from './controls';

/** The localized name of a task as the backend names it (`style`, `spam`). */
export function taskName(task: string): string {
  if (task === 'style') return t('llm.task_style');
  if (task === 'spam') return t('llm.task_spam');
  return task;
}

function taskList(tasks: string[]): string {
  return tasks.map(taskName).join(', ');
}

function isCode(e: unknown, code: string): boolean {
  return typeof e === 'object' && e !== null && (e as { code?: unknown }).code === code;
}

export interface ServerListOptions {
  /** Lists the servers again and hands them to the page; used where only the backend knows the result. */
  reload: () => Promise<void>;
  /** The list changed by an add, an edit or a removal. */
  onChange: (servers: LlmServer[]) => void;
}

export interface ServerList {
  root: HTMLElement;
  set(servers: LlmServer[]): void;
  /** Empties every password field (typed keys must not outlive the visible page). */
  clearKeys(): void;
  dispose(): void;
}

/** What a row says after an action. */
interface Note {
  text: string;
  error: boolean;
}

/**
 * The server list of the language model page: name, address, key mark and the tasks that use
 * each server, with add, edit, key, test and remove. Every text from a server (name, address)
 * reaches the DOM as text. A key field is always empty when shown.
 */
export function createServerList(opts: ServerListOptions): ServerList {
  let disposed = false;
  let servers: LlmServer[] = [];
  /** The rows whose edit form is open. */
  const editing = new Set<number>();
  const notes = new Map<number, Note>();
  /** The rows whose removal waits for the confirmation. */
  const confirmRemove = new Set<number>();

  const sec = section(t('llm.servers_title'), 'set-llm-servers-title');
  const list = el('ul', 'plain-list');
  list.id = 'set-llm-servers';
  const empty = el('p', 'muted', t('llm.no_servers'));
  // A removal whose key could not be deleted: the row is gone, so the message lives here.
  const listError = errorLine();

  const addForm = el('form', 'settings-form');
  addForm.id = 'set-llm-add';
  addForm.noValidate = true;
  const addName = textInput();
  const addUrl = textInput();
  addUrl.placeholder = 'http://192.168.0.10:1234';
  const addKey = textInput('password');
  addKey.autocomplete = 'new-password';
  const addError = errorLine();
  const addButton = submitButton(t('llm.server_add'));
  const addActions = el('div', 'actions');
  addActions.append(addButton);
  addForm.append(
    field(t('llm.server_name'), addName, 'set-llm-add-name'),
    field(t('llm.base_url'), addUrl, 'set-llm-add-url'),
    field(t('llm.api_key'), addKey, 'set-llm-add-key'),
    addActions, addError,
  );
  sec.append(el('p', 'muted', t('llm.servers_hint')), el('p', 'muted', t('llm.general_hint')), empty, list, listError, addForm);

  addForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (addButton.disabled) return;
    addButton.disabled = true;
    setError(addError, null);
    const key = addKey.value.trim();
    void (async () => {
      try {
        const added = await api.addLlmServer(addName.value.trim(), addUrl.value.trim(), key === '' ? null : key);
        if (disposed) return;
        addName.value = '';
        addUrl.value = '';
        addKey.value = '';
        servers = [...servers, added];
        render();
        opts.onChange(servers);
      } catch (e) {
        if (!disposed) setError(addError, errorText(e));
      } finally {
        if (!disposed) addButton.disabled = false;
      }
    })();
  });

  /** Runs one action of a row; its failure becomes the row's note. */
  async function act(id: number, control: HTMLButtonElement | null, work: () => Promise<void>, fail?: (e: unknown) => string): Promise<void> {
    if (control) control.disabled = true;
    notes.delete(id);
    try {
      await work();
    } catch (e) {
      if (disposed) return;
      notes.set(id, { text: fail ? fail(e) : errorText(e), error: true });
      render();
    } finally {
      if (control && !disposed) control.disabled = false;
    }
  }

  function renderRow(s: LlmServer): HTMLElement {
    const li = el('li', 'sig');
    li.id = `set-llm-server-${s.id}`;

    const head = el('div', 'sig-head');
    head.append(
      el('strong', undefined, s.name),
      el('span', 'muted', s.base_url),
      el('span', 'muted', s.has_key ? t('llm.key_set') : t('llm.key_unset')),
      el('span', 'muted', s.used_by.length > 0 ? t('llm.used_by', { tasks: taskList(s.used_by) }) : t('llm.unused')),
    );
    li.append(head);

    if (editing.has(s.id)) {
      const form = el('form', 'settings-form');
      form.id = `set-llm-edit-${s.id}`;
      form.noValidate = true;
      const name = textInput();
      name.value = s.name;
      const url = textInput();
      url.value = s.base_url;
      const save = submitButton(t('common.save'));
      const cancel = button(t('common.cancel'));
      const actions = el('div', 'actions');
      actions.append(save, cancel);
      form.append(field(t('llm.server_name'), name, `set-llm-name-${s.id}`), field(t('llm.base_url'), url, `set-llm-url-${s.id}`), actions);
      cancel.addEventListener('click', () => {
        editing.delete(s.id);
        notes.delete(s.id);
        render();
      });
      form.addEventListener('submit', (ev) => {
        ev.preventDefault();
        void act(s.id, save, async () => {
          const updated = await api.updateLlmServer(s.id, name.value.trim(), url.value.trim());
          if (disposed) return;
          editing.delete(s.id);
          servers = servers.map((x) => (x.id === s.id ? updated : x));
          render();
          opts.onChange(servers);
        });
      });
      li.append(form);
    }

    // The stored key is never shown: the field is empty, a typed value replaces the key.
    const key = textInput('password');
    key.autocomplete = 'new-password';
    key.placeholder = t('llm.key_field');
    key.setAttribute('aria-label', t('llm.key_field'));
    key.id = `set-llm-key-${s.id}`;
    const saveKey = button(t('llm.key_save'));
    saveKey.addEventListener('click', () => {
      const typed = key.value.trim();
      if (typed === '') return;
      void act(s.id, saveKey, async () => {
        await api.setLlmServerKey(s.id, typed);
        key.value = '';
        await opts.reload();
      });
    });
    const keyRow = el('div', 'actions');
    keyRow.append(key, saveKey);
    if (s.has_key) {
      const removeKey = button(t('llm.remove_key'));
      removeKey.addEventListener('click', () => void act(s.id, removeKey, async () => {
        await api.setLlmServerKey(s.id, null);
        key.value = '';
        await opts.reload();
      }));
      keyRow.append(removeKey);
    }
    li.append(keyRow);

    const actions = el('div', 'actions');
    if (!editing.has(s.id)) {
      const edit = button(t('llm.server_edit'));
      edit.addEventListener('click', () => {
        editing.add(s.id);
        render();
      });
      actions.append(edit);
    }
    const test = button(t('llm.server_test'));
    test.addEventListener('click', () => void act(s.id, test, async () => {
      const m = await api.testLlmServer(s.id, null);
      if (disposed) return;
      notes.set(s.id, { text: messageText(m), error: false });
      render();
    }));
    const remove = button(t('llm.server_remove'));
    remove.addEventListener('click', () => {
      confirmRemove.add(s.id);
      notes.delete(s.id);
      setError(listError, null);
      render();
    });
    const removeNow = button(t('llm.server_remove'), 'primary');
    removeNow.addEventListener('click', () => void act(s.id, removeNow, async () => {
      confirmRemove.delete(s.id);
      try {
        await api.removeLlmServer(s.id);
      } catch (e) {
        // Only the key could not be deleted: the server is gone, so the list is reloaded and
        // the message stays above the form.
        if (!isCode(e, 'llm_key_delete_failed')) throw e;
        await opts.reload();
        if (!disposed) setError(listError, errorText(e));
        return;
      }
      if (disposed) return;
      servers = servers.filter((x) => x.id !== s.id);
      notes.delete(s.id);
      render();
      opts.onChange(servers);
    }, (e) => (isCode(e, 'llm_server_in_use') && s.used_by.length > 0
      ? t('llm.in_use_refused', { tasks: taskList(s.used_by) })
      : errorText(e))));
    const cancelRemove = button(t('common.cancel'));
    cancelRemove.addEventListener('click', () => {
      confirmRemove.delete(s.id);
      render();
    });
    if (confirmRemove.has(s.id)) {
      const box = el('div', 'confirm');
      box.setAttribute('role', 'group');
      box.setAttribute('aria-label', t('llm.server_remove'));
      const choice = el('div', 'actions');
      choice.append(removeNow, cancelRemove);
      box.append(el('p', undefined, t('llm.remove_confirm', { name: s.name })), choice);
      actions.append(test);
      li.append(actions, box);
    } else {
      actions.append(test, remove);
      li.append(actions);
    }

    const note = notes.get(s.id);
    if (note?.error) {
      const line = errorLine();
      setError(line, note.text);
      li.append(line);
    } else if (note) {
      li.append(el('p', 'llm-result', note.text));
    }
    return li;
  }

  function render(): void {
    if (disposed) return;
    empty.hidden = servers.length > 0;
    list.replaceChildren(...servers.map(renderRow));
  }

  function clearKeys(): void {
    for (const i of sec.querySelectorAll<HTMLInputElement>('input[type=password]')) i.value = '';
  }

  render();

  return {
    clearKeys,
    root: sec,
    set(next) {
      servers = next;
      for (const id of [...editing]) if (!next.some((s) => s.id === id)) editing.delete(id);
      for (const id of [...confirmRemove]) if (!next.some((s) => s.id === id)) confirmRemove.delete(id);
      render();
    },
    dispose() {
      disposed = true;
      clearKeys();
    },
  };
}
