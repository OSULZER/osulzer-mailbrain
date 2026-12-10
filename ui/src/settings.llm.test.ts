import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { LlmServer, LlmTasks, SpamSettings } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      ...real.api,
      listLlmServers: m(), addLlmServer: m(), updateLlmServer: m(), setLlmServerKey: m(), removeLlmServer: m(),
      listLlmServerModels: m(), testLlmServer: m(), getLlmTasks: m(), setLlmTask: m(), setStyleCharBudget: m(),
      getSpamSettings: m(), getStatus: m(), getLanguage: m(),
    },
  };
});

const { api } = await import('./api');
const { createLlmSettings } = await import('./settings/llm');
const { setLanguage } = await import('./i18n');

const settle = () => new Promise((r) => setTimeout(r, 0));

const server = (over: Partial<LlmServer> = {}): LlmServer => ({
  id: 1, name: 'Lokal', base_url: 'http://192.168.0.10:1234/v1', has_key: false, private: true, used_by: [], ...over,
});
const tasks = (over: Partial<LlmTasks> = {}): LlmTasks => ({ style: null, spam: null, char_budget: 30000, ...over });
const spam = (over: Partial<SpamSettings> = {}): SpamSettings => ({
  enabled: false, endpoint_set: true, endpoint_private: true, threshold: 80, junk_folder: 'Spam', junk_is_inbox: false,
  sound: false, waiting: 0, ...over,
});

const SPAM_NOTICE = 'Achtung: Der Spam-Filter ist für mindestens ein Postfach eingeschaltet. Von neu eintreffenden Mails werden Absender, Betreff und der Anfang des Textes an diesen Dienst geschickt.';
const STYLE_WARNING = 'Achtung: Beim Erzeugen werden Auszüge deiner gesendeten Mails an diesen Dienst geschickt.';

type Switch = HTMLElement & { checked: boolean; disabled: boolean };

beforeEach(() => {
  vi.resetAllMocks();
  document.body.replaceChildren();
  vi.mocked(api.listLlmServers).mockResolvedValue([server()]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks());
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam());
  vi.mocked(api.listLlmServerModels).mockResolvedValue([]);
  vi.mocked(api.setLlmTask).mockResolvedValue(undefined);
});
afterEach(() => setLanguage('de'));

async function open(ids: number[] = [7]) {
  const page = createLlmSettings(async () => ids);
  document.body.append(page.root);
  await settle();
  await settle();
  return page;
}
const btn = (root: HTMLElement, text: string) => [...root.querySelectorAll('button')].find((b) => b.textContent === text)!;
const input = (root: HTMLElement, id: string) => root.querySelector<HTMLInputElement>(`#${id}`)!;
const select = (root: HTMLElement, id: string) => root.querySelector<HTMLSelectElement>(`#${id}`)!;
const sw = (root: HTMLElement, id: string) => root.querySelector<Switch>(`#${id}`)!;
const row = (root: HTMLElement, id: number) => root.querySelector<HTMLElement>(`#set-llm-server-${id}`)!;
const alerts = (root: HTMLElement) =>
  [...root.querySelectorAll<HTMLElement>('.error[role="alert"]')].filter((e) => !e.hidden).map((e) => e.textContent);
const type = (el: HTMLInputElement, value: string, event = 'input') => {
  el.value = value;
  el.dispatchEvent(new Event(event, { bubbles: true }));
};
const pick = (el: HTMLSelectElement, value: string) => {
  el.value = value;
  el.dispatchEvent(new Event('change', { bubbles: true }));
};
const toggle = (s: Switch) => {
  s.checked = !s.checked;
  s.dispatchEvent(new Event('change', { bubbles: true }));
};
const submit = (form: HTMLElement) => form.dispatchEvent(new Event('submit', { cancelable: true }));
const spamNotice = (root: HTMLElement) => {
  const n = root.querySelector<HTMLElement>('.spam-notice')!;
  return !n.hidden && n.textContent === SPAM_NOTICE;
};
const styleWarning = (root: HTMLElement) => {
  const n = root.querySelector<HTMLElement>('.style-notice')!;
  return !n.hidden && n.textContent === STYLE_WARNING;
};

// --- server list ---

test('the server section lists name, address, key mark and the tasks that use the server', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([
    server({ id: 1, has_key: true, used_by: ['style', 'spam'] }),
    server({ id: 2, name: 'Cloud', base_url: 'https://api.example.com/v1', private: false }),
  ]);
  const { root } = await open();
  expect(root.querySelector('#set-llm-servers-title')!.textContent).toBe('Server');
  const a = row(root, 1).textContent!;
  expect(a).toContain('Lokal');
  expect(a).toContain('http://192.168.0.10:1234/v1');
  expect(a).toContain('Schlüssel gesetzt');
  expect(a).toContain('Schreibstil, Spam-Entscheidung');
  const b = row(root, 2).textContent!;
  expect(b).toContain('Kein Schlüssel');
  expect(b).not.toContain('Schreibstil');
});

test('server names, addresses and model names are text, never markup', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ name: '<img src=x onerror=alert(1)>', used_by: ['spam'] })]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: '<b>m</b>', no_thinking: false } }));
  vi.mocked(api.listLlmServerModels).mockResolvedValue(['<i>x</i>']);
  const { root } = await open();
  expect(root.querySelector('img, b, i')).toBeNull();
  expect(row(root, 1).textContent).toContain('<img src=x onerror=alert(1)>');
});

test('a load error is shown and nothing else breaks', async () => {
  vi.mocked(api.listLlmServers).mockRejectedValue('Datenbankfehler.');
  const { root } = await open();
  expect(alerts(root)).toEqual(['Datenbankfehler.']);
});

test('adding a server sends name, address and an optional key and clears the form', async () => {
  vi.mocked(api.addLlmServer).mockResolvedValue(server({ id: 5, name: 'Neu', has_key: true }));
  const { root } = await open();
  expect(input(root, 'set-llm-add-key').type).toBe('password');
  type(input(root, 'set-llm-add-name'), ' Neu ');
  type(input(root, 'set-llm-add-url'), 'http://10.0.0.1:1234');
  type(input(root, 'set-llm-add-key'), 'sk-secret');
  submit(root.querySelector('#set-llm-add')!);
  await settle();
  expect(api.addLlmServer).toHaveBeenCalledWith('Neu', 'http://10.0.0.1:1234', 'sk-secret');
  expect(row(root, 5).textContent).toContain('Neu');
  expect(input(root, 'set-llm-add-name').value).toBe('');
  expect(input(root, 'set-llm-add-key').value).toBe('');
});

test('adding without a key sends null; a refusal stays in the form and the typed values stay', async () => {
  vi.mocked(api.addLlmServer).mockRejectedValue({ code: 'llm_server_name_taken' });
  const { root } = await open();
  type(input(root, 'set-llm-add-name'), 'Lokal');
  type(input(root, 'set-llm-add-url'), 'http://x');
  submit(root.querySelector('#set-llm-add')!);
  await settle();
  expect(api.addLlmServer).toHaveBeenCalledWith('Lokal', 'http://x', null);
  expect(alerts(root)).toEqual(['Ein Server mit diesem Namen gibt es schon.']);
  expect(input(root, 'set-llm-add-name').value).toBe('Lokal');
  expect(root.querySelectorAll('#set-llm-servers > li')).toHaveLength(1);
});

test('editing changes name and address and keeps the rest', async () => {
  vi.mocked(api.updateLlmServer).mockResolvedValue(server({ name: 'Umbenannt', base_url: 'http://h/v1' }));
  const { root } = await open();
  btn(row(root, 1), 'Bearbeiten').click();
  expect(input(root, 'set-llm-name-1').value).toBe('Lokal');
  type(input(root, 'set-llm-name-1'), 'Umbenannt');
  type(input(root, 'set-llm-url-1'), 'http://h');
  submit(root.querySelector('#set-llm-edit-1')!);
  await settle();
  expect(api.updateLlmServer).toHaveBeenCalledWith(1, 'Umbenannt', 'http://h');
  expect(row(root, 1).textContent).toContain('Umbenannt');
  expect(root.querySelector('#set-llm-edit-1')).toBeNull();
});

test('editing can be cancelled and a refusal shows in the row', async () => {
  vi.mocked(api.updateLlmServer).mockRejectedValue({ code: 'llm_url_example' });
  const { root } = await open();
  btn(row(root, 1), 'Bearbeiten').click();
  submit(root.querySelector('#set-llm-edit-1')!);
  await settle();
  expect(alerts(root)).toEqual(['Bitte eine Adresse wie http://192.168.1.10:1234/v1 eingeben.']);
  btn(row(root, 1), 'Abbrechen').click();
  expect(root.querySelector('#set-llm-edit-1')).toBeNull();
});

test('the key field is a password field that is empty even when a key is stored', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ has_key: true })]);
  const { root } = await open();
  const key = input(root, 'set-llm-key-1');
  expect(key.type).toBe('password');
  expect(key.value).toBe('');
  expect(row(root, 1).textContent).toContain('Schlüssel gesetzt');
});

test('saving an empty key field does nothing; a typed key is saved and the field cleared', async () => {
  vi.mocked(api.setLlmServerKey).mockResolvedValue(undefined);
  const { root } = await open();
  btn(row(root, 1), 'Schlüssel speichern').click();
  await settle();
  expect(api.setLlmServerKey).not.toHaveBeenCalled();

  vi.mocked(api.listLlmServers).mockResolvedValue([server({ has_key: true })]);
  type(input(root, 'set-llm-key-1'), '  sk-1  ');
  btn(row(root, 1), 'Schlüssel speichern').click();
  await settle();
  expect(api.setLlmServerKey).toHaveBeenCalledWith(1, 'sk-1');
  expect(input(root, 'set-llm-key-1').value).toBe('');
  expect(row(root, 1).textContent).toContain('Schlüssel gesetzt');
});

test('"Schlüssel entfernen" exists only with a key and clears it', async () => {
  let { root } = await open();
  expect(btn(row(root, 1), 'Schlüssel entfernen')).toBeUndefined();
  document.body.replaceChildren();
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ has_key: true })]);
  vi.mocked(api.setLlmServerKey).mockResolvedValue(undefined);
  ({ root } = await open());
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ has_key: false })]);
  btn(row(root, 1), 'Schlüssel entfernen').click();
  await settle();
  expect(api.setLlmServerKey).toHaveBeenCalledWith(1, null);
  expect(row(root, 1).textContent).toContain('Kein Schlüssel');
});

const removeConfirmed = async (root: HTMLElement, id: number) => {
  btn(row(root, id), 'Entfernen').click();
  btn(row(root, id), 'Entfernen').click();
  await settle();
};

test('removing a server removes its row', async () => {
  vi.mocked(api.removeLlmServer).mockResolvedValue(undefined);
  const { root } = await open();
  await removeConfirmed(root, 1);
  expect(api.removeLlmServer).toHaveBeenCalledWith(1);
  expect(row(root, 1)).toBeNull();
});

test('a refused removal says which tasks use the server, in words, from used_by', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ used_by: ['style', 'spam'] })]);
  vi.mocked(api.removeLlmServer).mockRejectedValue({ code: 'llm_server_in_use', params: { tasks: 'style, spam' } });
  const { root } = await open();
  await removeConfirmed(root, 1);
  expect(api.removeLlmServer).toHaveBeenCalledWith(1);
  expect(row(root, 1)).not.toBeNull();
  expect(alerts(root)).toEqual([
    'Der Server wird noch für Schreibstil, Spam-Entscheidung verwendet. Bitte zuerst eine andere Zuweisung wählen.',
  ]);
});

test('a removal where only the key could not be deleted drops the row and keeps the message', async () => {
  vi.mocked(api.removeLlmServer).mockRejectedValue({ code: 'llm_key_delete_failed' });
  const { root } = await open();
  // The server is gone although the call failed: the list must say so.
  vi.mocked(api.listLlmServers).mockResolvedValue([]);
  await removeConfirmed(root, 1);
  await settle();
  expect(row(root, 1)).toBeNull();
  expect(alerts(root)).toEqual(['Der Server wurde entfernt, aber sein Schlüssel konnte nicht aus dem Schlüsselbund gelöscht werden.']);
});

test('removing asks first: nothing is removed before the confirmation, and it can be cancelled', async () => {
  vi.mocked(api.removeLlmServer).mockResolvedValue(undefined);
  const { root } = await open();
  btn(row(root, 1), 'Entfernen').click();
  const box = row(root, 1).querySelector<HTMLElement>('.confirm')!;
  expect(box.textContent).toContain('Server „Lokal“ entfernen? Sein gespeicherter Schlüssel wird ebenfalls gelöscht.');
  expect(api.removeLlmServer).not.toHaveBeenCalled();
  btn(row(root, 1), 'Abbrechen').click();
  expect(row(root, 1).querySelector('.confirm')).toBeNull();
  await settle();
  expect(api.removeLlmServer).not.toHaveBeenCalled();
  expect(row(root, 1)).not.toBeNull();
  await removeConfirmed(root, 1);
  expect(api.removeLlmServer).toHaveBeenCalledTimes(1);
});

test('the test button of a row tests the server without a model', async () => {
  vi.mocked(api.testLlmServer).mockResolvedValue({ code: 'llm_server_ok' });
  const { root } = await open();
  btn(row(root, 1), 'Testen').click();
  await settle();
  expect(api.testLlmServer).toHaveBeenCalledWith(1, null);
  expect(row(root, 1).textContent).toContain('Verbindung in Ordnung.');
  vi.mocked(api.testLlmServer).mockRejectedValue({ code: 'llm_unreachable' });
  btn(row(root, 1), 'Testen').click();
  await settle();
  expect(alerts(root)).toEqual(['Der Dienst ist nicht erreichbar.']);
});

// --- the two task sections ---

test('a stored assignment fills server, model and the thinking switch of its section', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ id: 1 }), server({ id: 2, name: 'Zwei' })]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({
    style: { server_id: 2, model: 'big', no_thinking: true },
    spam: { server_id: 1, model: 'small', no_thinking: false },
  }));
  const { root } = await open();
  expect(root.querySelector('#set-llm-style-title')!.textContent).toBe('Schreibstil');
  expect(root.querySelector('#set-llm-spam-title')!.textContent).toBe('Spam-Entscheidung');
  expect(select(root, 'set-llm-style-server').value).toBe('2');
  expect(input(root, 'set-llm-style-model').value).toBe('big');
  expect(sw(root, 'set-llm-style-no-thinking').checked).toBe(true);
  expect(select(root, 'set-llm-spam-server').value).toBe('1');
  expect(input(root, 'set-llm-spam-model').value).toBe('small');
  expect(sw(root, 'set-llm-spam-no-thinking').checked).toBe(false);
  const options = [...select(root, 'set-llm-spam-server').options].map((o) => o.textContent);
  expect(options).toEqual(['Keiner', 'Lokal', 'Zwei']);
  expect(root.textContent).toContain('kleines, schnelles Modell');
  expect(input(root, 'set-llm-budget').value).toBe('30000');
});

test('the models of the assigned server are offered as suggestions and a stored model outside the list stays', async () => {
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'old', no_thinking: false } }));
  vi.mocked(api.listLlmServerModels).mockResolvedValue(['qwen3', 'llama3']);
  const { root } = await open();
  expect(api.listLlmServerModels).toHaveBeenCalledWith(1);
  const list = root.querySelector<HTMLDataListElement>('#set-llm-spam-models')!;
  expect([...list.options].map((o) => o.value)).toEqual(['qwen3', 'llama3']);
  expect(input(root, 'set-llm-spam-model').getAttribute('list')).toBe('set-llm-spam-models');
  expect(input(root, 'set-llm-spam-model').value).toBe('old');
});

test('choosing a server loads its models; with an empty model nothing is saved and no error shows', async () => {
  vi.mocked(api.listLlmServerModels).mockResolvedValue(['a', 'b']);
  const { root } = await open();
  pick(select(root, 'set-llm-spam-server'), '1');
  await settle();
  expect(api.listLlmServerModels).toHaveBeenCalledWith(1);
  expect([...root.querySelector<HTMLDataListElement>('#set-llm-spam-models')!.options].map((o) => o.value)).toEqual(['a', 'b']);
  expect(api.setLlmTask).not.toHaveBeenCalled();
  expect(alerts(root)).toEqual([]);
});

test('a typed model is saved on change, not per keystroke', async () => {
  const { root } = await open();
  pick(select(root, 'set-llm-spam-server'), '1');
  await settle();
  const model = input(root, 'set-llm-spam-model');
  type(model, 'qw');
  type(model, 'qwen-typed');
  expect(api.setLlmTask).not.toHaveBeenCalled();
  model.dispatchEvent(new Event('change', { bubbles: true }));
  await settle();
  expect(api.setLlmTask).toHaveBeenCalledTimes(1);
  expect(api.setLlmTask).toHaveBeenCalledWith('spam', 1, 'qwen-typed', false);
});

const needModel = (root: HTMLElement, task: string) => {
  const h = root.querySelector<HTMLElement>(`#set-llm-${task}-need-model`)!;
  return !h.hidden && h.textContent === 'Bitte ein Modell wählen.' && h.classList.contains('muted');
};

test('choosing another server empties the model and saves nothing until a model is given', async () => {
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ style: { server_id: 1, model: 'm', no_thinking: false } }));
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ id: 1 }), server({ id: 2, name: 'Zwei' })]);
  const { root } = await open();
  expect(needModel(root, 'style')).toBe(false);
  pick(select(root, 'set-llm-style-server'), '2');
  await settle();
  expect(api.setLlmTask).not.toHaveBeenCalled();
  expect(input(root, 'set-llm-style-model').value).toBe('');
  expect(needModel(root, 'style')).toBe(true);
  expect(alerts(root)).toEqual([]);
  // The switch does not save either, while the model is missing.
  toggle(sw(root, 'set-llm-style-no-thinking'));
  await settle();
  expect(api.setLlmTask).not.toHaveBeenCalled();
  // A model completes it: one call with the new server and that model.
  type(input(root, 'set-llm-style-model'), 'neu', 'change');
  await settle();
  expect(api.setLlmTask).toHaveBeenCalledTimes(1);
  expect(api.setLlmTask).toHaveBeenCalledWith('style', 2, 'neu', true);
  expect(needModel(root, 'style')).toBe(false);
});

test('going back to the stored server restores no model, and a reload shows the stored assignment', async () => {
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'm', no_thinking: false } }));
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ id: 1 }), server({ id: 2, name: 'Zwei' })]);
  const { root } = await open();
  pick(select(root, 'set-llm-spam-server'), '2');
  pick(select(root, 'set-llm-spam-server'), '1');
  await settle();
  expect(input(root, 'set-llm-spam-model').value).toBe('');
  expect(api.setLlmTask).not.toHaveBeenCalled();
  expect(needModel(root, 'spam')).toBe(true);
  document.body.replaceChildren();
  const again = await open();
  expect(select(again.root, 'set-llm-spam-server').value).toBe('1');
  expect(input(again.root, 'set-llm-spam-model').value).toBe('m');
  expect(needModel(again.root, 'spam')).toBe(false);
});

test('the hint also shows for a first server without a model and goes with a typed model or with "none"', async () => {
  const { root } = await open();
  expect(needModel(root, 'spam')).toBe(false);
  pick(select(root, 'set-llm-spam-server'), '1');
  expect(needModel(root, 'spam')).toBe(true);
  type(input(root, 'set-llm-spam-model'), 'x');
  expect(needModel(root, 'spam')).toBe(false);
  type(input(root, 'set-llm-spam-model'), '');
  expect(needModel(root, 'spam')).toBe(true);
  pick(select(root, 'set-llm-spam-server'), '');
  expect(needModel(root, 'spam')).toBe(false);
});

test('the switch saves with the current values once the assignment is complete', async () => {
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ style: { server_id: 1, model: 'm', no_thinking: false } }));
  const { root } = await open();
  toggle(sw(root, 'set-llm-style-no-thinking'));
  await settle();
  expect(api.setLlmTask).toHaveBeenLastCalledWith('style', 1, 'm', true);
});

test('choosing none clears the task', async () => {
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'm', no_thinking: true } }));
  const { root } = await open();
  pick(select(root, 'set-llm-spam-server'), '');
  await settle();
  expect(api.setLlmTask).toHaveBeenCalledWith('spam', null, null, false);
  expect(input(root, 'set-llm-spam-model').value).toBe('');
});

test('a saved task refreshes the list of who uses which server', async () => {
  const { root } = await open();
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ used_by: ['spam'] })]);
  pick(select(root, 'set-llm-spam-server'), '1');
  type(input(root, 'set-llm-spam-model'), 'm', 'change');
  await settle();
  await settle();
  expect(api.setLlmTask).toHaveBeenCalledWith('spam', 1, 'm', false);
  expect(row(root, 1).textContent).toContain('Spam-Entscheidung');
});

test('a refused save shows the error in its section', async () => {
  vi.mocked(api.setLlmTask).mockRejectedValue({ code: 'llm_need_model' });
  const { root } = await open();
  pick(select(root, 'set-llm-spam-server'), '1');
  type(input(root, 'set-llm-spam-model'), 'x', 'change');
  await settle();
  expect(alerts(root)).toEqual(['Bitte ein Modell wählen.']);
});

test('a failed model listing leaves the field usable and shows the error inline', async () => {
  vi.mocked(api.listLlmServerModels).mockRejectedValue({ code: 'llm_unreachable' });
  const { root } = await open();
  pick(select(root, 'set-llm-spam-server'), '1');
  await settle();
  expect(alerts(root)).toEqual(['Der Dienst ist nicht erreichbar.']);
  const model = input(root, 'set-llm-spam-model');
  expect(model.disabled).toBe(false);
  type(model, 'by-hand', 'change');
  await settle();
  expect(api.setLlmTask).toHaveBeenCalledWith('spam', 1, 'by-hand', false);
});

test('the test button of a section tests server and the model currently in the field', async () => {
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'small', no_thinking: false } }));
  vi.mocked(api.testLlmServer).mockResolvedValue({ code: 'llm_test_ok', params: { model: 'typed' } });
  const { root } = await open();
  const section = root.querySelector<HTMLElement>('#set-llm-spam-section')!;
  expect(btn(section, 'Verbindung testen').disabled).toBe(false);
  type(input(root, 'set-llm-spam-model'), 'typed');
  btn(section, 'Verbindung testen').click();
  await settle();
  expect(api.testLlmServer).toHaveBeenCalledWith(1, 'typed', 'spam');
  expect(section.textContent).toContain('Verbindung in Ordnung (Modell typed).');
});

test('the style section tests with task style, the server rows with none', async () => {
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ style: { server_id: 1, model: 'm', no_thinking: false } }));
  vi.mocked(api.testLlmServer).mockResolvedValue({ code: 'llm_test_ok', params: { model: 'm' } });
  const { root } = await open();
  btn(root.querySelector('#set-llm-style-section')!, 'Verbindung testen').click();
  await settle();
  expect(api.testLlmServer).toHaveBeenCalledWith(1, 'm', 'style');
});

test('the test button of a section is disabled while no server is chosen', async () => {
  const { root } = await open();
  expect(btn(root.querySelector('#set-llm-style-section')!, 'Verbindung testen').disabled).toBe(true);
});

test('the character budget belongs to the writing style section and saves on change', async () => {
  vi.mocked(api.setStyleCharBudget).mockResolvedValue(undefined);
  const { root } = await open();
  expect(root.querySelector('#set-llm-style-section')!.contains(input(root, 'set-llm-budget'))).toBe(true);
  type(input(root, 'set-llm-budget'), '5000', 'change');
  await settle();
  expect(api.setStyleCharBudget).toHaveBeenCalledWith(5000);
  type(input(root, 'set-llm-budget'), '10', 'change');
  await settle();
  expect(api.setStyleCharBudget).toHaveBeenCalledTimes(1);
  expect(alerts(root)).toEqual(['Bitte ein Zeichenbudget von 5.000 bis 200.000 eingeben.']);
});

// --- the notices ---

test('spam notice: the spam server is public and a mailbox has the filter on', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([
    server({ id: 1, private: true }), server({ id: 2, name: 'Cloud', private: false }),
  ]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 2, model: 'm', no_thinking: false } }));
  vi.mocked(api.getSpamSettings).mockImplementation(async (id) => spam({ enabled: id === 8 }));
  const { root } = await open([7, 8]);
  expect(spamNotice(root)).toBe(true);
  expect(root.querySelector('#set-llm-spam-section')!.contains(root.querySelector('.spam-notice'))).toBe(true);
  expect(styleWarning(root)).toBe(false);
});

test('no spam notice when the public server is only used for the style, even with the filter on', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([
    server({ id: 1, private: true }), server({ id: 2, name: 'Cloud', private: false }),
  ]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({
    style: { server_id: 2, model: 'm', no_thinking: false },
    spam: { server_id: 1, model: 'm', no_thinking: false },
  }));
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: true }));
  const { root } = await open();
  expect(spamNotice(root)).toBe(false);
  expect(styleWarning(root)).toBe(true);
});

test('no spam notice while the filter is off everywhere, or without a spam server', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ private: false })]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'm', no_thinking: false } }));
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: false }));
  let { root } = await open();
  expect(spamNotice(root)).toBe(false);
  document.body.replaceChildren();
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks());
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: true }));
  ({ root } = await open());
  expect(spamNotice(root)).toBe(false);
});

test('a private spam server asks nothing and shows no notice', async () => {
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'm', no_thinking: false } }));
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: true }));
  const { root } = await open();
  expect(api.getSpamSettings).not.toHaveBeenCalled();
  expect(spamNotice(root)).toBe(false);
});

test('choosing a public server for the spam task shows the notice and choosing a private one hides it', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([
    server({ id: 1, private: true }), server({ id: 2, name: 'Cloud', private: false }),
  ]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'm', no_thinking: false } }));
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: true }));
  const { root } = await open();
  expect(spamNotice(root)).toBe(false);
  pick(select(root, 'set-llm-spam-server'), '2');
  type(input(root, 'set-llm-spam-model'), 'm2', 'change');
  await settle();
  await settle();
  expect(spamNotice(root)).toBe(true);
  pick(select(root, 'set-llm-spam-server'), '1');
  type(input(root, 'set-llm-spam-model'), 'm1', 'change');
  await settle();
  await settle();
  expect(spamNotice(root)).toBe(false);
});

test('a privacy notice must not fail silent: when no mailbox can be asked it shows', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ private: false })]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'm', no_thinking: false } }));
  vi.mocked(api.getSpamSettings).mockRejectedValue('Datenbankfehler.');
  const { root } = await open([7]);
  expect(spamNotice(root)).toBe(true);
  document.body.replaceChildren();
  vi.mocked(api.getSpamSettings).mockImplementation(async (id) => {
    if (id === 7) throw new Error('x');
    return spam({ enabled: false });
  });
  const second = await open([7, 8]);
  expect(spamNotice(second.root)).toBe(false);
});

test('shown() checks the filter again', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ private: false })]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'm', no_thinking: false } }));
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: false }));
  const page = await open();
  expect(spamNotice(page.root)).toBe(false);
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: true }));
  page.shown!();
  await settle();
  await settle();
  expect(spamNotice(page.root)).toBe(true);
});

// --- English and texts ---

test('the page is English', async () => {
  setLanguage('en');
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ has_key: true, used_by: ['style', 'spam'] })]);
  vi.mocked(api.removeLlmServer).mockRejectedValue({ code: 'llm_server_in_use', params: { tasks: 'style, spam' } });
  const { root } = await open();
  expect(root.querySelector('#set-llm-servers-title')!.textContent).toBe('Servers');
  expect(root.querySelector('#set-llm-style-title')!.textContent).toBe('Writing style');
  expect(root.querySelector('#set-llm-spam-title')!.textContent).toBe('Spam decision');
  expect(row(root, 1).textContent).toContain('Key set');
  expect(row(root, 1).textContent).toContain('Writing style, Spam decision');
  expect([...select(root, 'set-llm-spam-server').options].map((o) => o.textContent)).toEqual(['None', 'Lokal']);
  btn(row(root, 1), 'Remove').click();
  btn(row(root, 1), 'Remove').click();
  await settle();
  expect(alerts(root)).toEqual([
    'The server is still used for Writing style, Spam decision. Please choose another assignment first.',
  ]);
});

test('the server list shows the general hint', async () => {
  const { root } = await open();
  expect(root.querySelector('#set-llm-servers-title')!.parentElement!.textContent).toContain(
    'Hat die Adresse keinen Pfad, wird „/v1“ ergänzt.');
});

test('the texts for a missing assignment name server and model of the task, in both languages', async () => {
  const { de } = await import('./i18n/de');
  const { en } = await import('./i18n/en');
  for (const k of ['msg.style_no_endpoint', 'style.set_up_first'] as const) {
    expect(de[k], k).toContain('Server und ein Modell für den Schreibstil');
    expect(de[k], k).toContain('Einstellungen → Sprachmodelle');
    expect(en[k], k).toContain('server and a model for “Writing style”');
    expect(en[k], k).toContain('Settings → Language models');
  }
  for (const k of ['msg.spam_no_endpoint', 'spam.no_endpoint'] as const) {
    expect(de[k], k).toContain('Spam-Entscheidung');
    expect(de[k], k).toContain('Einstellungen → Sprachmodelle');
    expect(en[k], k).toContain('“Spam decision”');
    expect(en[k], k).toContain('Settings → Language models');
  }
  for (const k of ['llm.model', 'msg.llm_need_url']) {
    expect(k in de, k).toBe(false);
    expect(k in en, k).toBe(false);
  }
});

test('the new texts exist in German and English', async () => {
  const { de } = await import('./i18n/de');
  const { en } = await import('./i18n/en');
  const keys = Object.keys(de).filter((k) => k.startsWith('llm.') || k.startsWith('msg.llm_'));
  expect(keys.length).toBeGreaterThan(20);
  for (const k of keys as (keyof typeof de)[]) {
    expect(en[k], k).toBeTruthy();
    expect(de[k], k).toBeTruthy();
  }
});

// --- fix round 1 ---

const passwords = (root: HTMLElement) => [...root.querySelectorAll<HTMLInputElement>('input[type=password]')];

test('typed keys are cleared when the page is left, also after a failed add', async () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ has_key: true })]);
  vi.mocked(api.addLlmServer).mockRejectedValue({ code: 'llm_server_name_taken' });
  const page = await open();
  type(input(page.root, 'set-llm-key-1'), 'sk-unsaved');
  type(input(page.root, 'set-llm-add-name'), 'X');
  type(input(page.root, 'set-llm-add-url'), 'http://x');
  type(input(page.root, 'set-llm-add-key'), 'sk-add');
  submit(page.root.querySelector('#set-llm-add')!);
  await settle();
  // Still there while the page is visible, so the user can retry.
  expect(input(page.root, 'set-llm-add-key').value).toBe('sk-add');
  expect(passwords(page.root).length).toBeGreaterThan(1);
  page.hidden!();
  expect(passwords(page.root).map((i) => i.value)).toEqual(passwords(page.root).map(() => ''));
});

test('typed keys are cleared on dispose', async () => {
  const page = await open();
  type(input(page.root, 'set-llm-key-1'), 'sk-unsaved');
  type(input(page.root, 'set-llm-add-key'), 'sk-add');
  page.dispose();
  expect(passwords(page.root).every((i) => i.value === '')).toBe(true);
});

test('the settings shell calls hidden() when another page is chosen', async () => {
  const { mountSettings, resetSettingsSelection } = await import('./settings');
  resetSettingsSelection();
  vi.mocked(api.getStatus).mockResolvedValue([]);
  const panel = document.createElement('div');
  document.body.append(panel);
  const s = mountSettings(panel);
  await settle();
  panel.querySelector<HTMLElement>('#set-nav-llm')!.click();
  await settle();
  await settle();
  const key = input(panel, 'set-llm-add-key');
  type(key, 'sk-add');
  panel.querySelector<HTMLElement>('#set-nav-language')!.click();
  await settle();
  expect(key.isConnected).toBe(false);
  expect(key.value).toBe('');
  s.dispose();
});

// privacy notice, the paths the old tests covered

const publicSpam = () => {
  vi.mocked(api.listLlmServers).mockResolvedValue([server({ private: false })]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'm', no_thinking: false } }));
};

test('notice: the account list itself failing shows the notice', async () => {
  publicSpam();
  const page = createLlmSettings(async () => { throw 'Datenbankfehler.'; });
  document.body.append(page.root);
  await settle();
  await settle();
  expect(spamNotice(page.root)).toBe(true);
});

test('notice: no accounts, no notice', async () => {
  publicSpam();
  const { root } = await open([]);
  expect(spamNotice(root)).toBe(false);
});

test('notice: English text', async () => {
  setLanguage('en');
  publicSpam();
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: true }));
  const { root } = await open();
  const n = root.querySelector<HTMLElement>('.spam-notice')!;
  expect(n.hidden).toBe(false);
  expect(n.textContent).toBe('Note: the spam filter is on for at least one mailbox. The sender, subject and start of the text of newly arriving mail are sent to this service.');
});

test('notice: one failing mailbox does not hide another with the filter on', async () => {
  publicSpam();
  vi.mocked(api.getSpamSettings).mockImplementation(async (id) => {
    if (id === 7) throw 'Datenbankfehler.';
    return spam({ enabled: true });
  });
  const { root } = await open([7, 8]);
  expect(spamNotice(root)).toBe(true);
});

test('a failed first load is tried again when the page is shown', async () => {
  vi.mocked(api.listLlmServers).mockRejectedValue('Datenbankfehler.');
  const page = await open();
  expect(alerts(page.root)).toEqual(['Datenbankfehler.']);
  expect(row(page.root, 1)).toBeNull();
  vi.mocked(api.listLlmServers).mockResolvedValue([server()]);
  vi.mocked(api.getLlmTasks).mockResolvedValue(tasks({ spam: { server_id: 1, model: 'm', no_thinking: false } }));
  page.shown!();
  await settle();
  await settle();
  expect(alerts(page.root)).toEqual([]);
  expect(row(page.root, 1)).not.toBeNull();
  expect(input(page.root, 'set-llm-spam-model').value).toBe('m');
});
