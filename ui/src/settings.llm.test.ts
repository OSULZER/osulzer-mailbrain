import { beforeEach, expect, test, vi } from 'vitest';
import type { LlmSettings } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      ...real.api, getLlmSettings: m(), setLlmSettings: m(), setLlmApiKey: m(), listLlmModels: m(), testLlmEndpoint: m(),
    },
  };
});

const { api } = await import('./api');
const { createLlmSettings } = await import('./settings/llm');

const settle = () => new Promise((r) => setTimeout(r, 0));
const llm = (over: Partial<LlmSettings> = {}): LlmSettings => ({
  base_url: 'http://192.168.0.10:1234/v1', model: 'qwen3', has_api_key: false, is_private: true, char_budget: 30000, no_thinking: false, ...over,
});

beforeEach(() => {
  vi.resetAllMocks();
  document.body.replaceChildren();
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm());
});

async function open() {
  const page = createLlmSettings();
  document.body.append(page.root);
  await settle();
  return page.root;
}
const btn = (root: HTMLElement, text: string) => [...root.querySelectorAll('button')].find((b) => b.textContent === text)!;
const input = (root: HTMLElement, id: string) => root.querySelector<HTMLInputElement>(`#${id}`)!;
const shown = (root: HTMLElement) => {
  const w = root.querySelector<HTMLElement>('.warning')!;
  return !w.hidden && w.textContent === WARNING;
};
const WARNING = 'Achtung: Beim Erzeugen werden Auszüge deiner gesendeten Mails an diesen Dienst geschickt.';

test('loads the saved values', async () => {
  const root = await open();
  expect(input(root, 'set-llm-url').value).toBe('http://192.168.0.10:1234/v1');
  expect(input(root, 'set-llm-model').value).toBe('qwen3');
  expect(input(root, 'set-llm-budget').value).toBe('30000');
});

test('a late load does not overwrite typed values but fills the untouched ones', async () => {
  let answer!: (s: LlmSettings) => void;
  vi.mocked(api.getLlmSettings).mockImplementation(() => new Promise((r) => { answer = r; }));
  const root = await open();
  const url = input(root, 'set-llm-url');
  url.value = 'http://192.168.0.20:8080';
  url.dispatchEvent(new Event('input', { bubbles: true }));
  answer(llm());
  await settle();
  expect(url.value).toBe('http://192.168.0.20:8080');
  expect(input(root, 'set-llm-model').value).toBe('qwen3');
  expect(input(root, 'set-llm-budget').value).toBe('30000');
});

test('nothing can be saved before the first load answered', async () => {
  let answer!: (s: LlmSettings) => void;
  vi.mocked(api.getLlmSettings).mockImplementation(() => new Promise((r) => { answer = r; }));
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm({ model: 'm2' }));
  const root = await open();
  const model = input(root, 'set-llm-model');
  model.value = 'm2';
  model.dispatchEvent(new Event('input', { bubbles: true }));
  const budget = input(root, 'set-llm-budget');
  budget.value = '30000';
  budget.dispatchEvent(new Event('input', { bubbles: true }));
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.setLlmSettings).not.toHaveBeenCalled();
  for (const text of ['Speichern', 'Verbindung testen', 'Modelle laden', 'Schlüssel entfernen']) {
    expect(btn(root, text).disabled).toBe(true);
  }
  answer(llm());
  await settle();
  expect(btn(root, 'Speichern').disabled).toBe(false);
  expect(model.value).toBe('m2');
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.setLlmSettings).toHaveBeenCalledWith('http://192.168.0.10:1234/v1', 'm2', 30000, false);
});

test('the buttons work again after a failed first load', async () => {
  vi.mocked(api.getLlmSettings).mockRejectedValue('Datenbankfehler.');
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm());
  const root = await open();
  expect(root.querySelector('.error:not([hidden])')!.textContent).toBe('Datenbankfehler.');
  for (const text of ['Speichern', 'Verbindung testen', 'Modelle laden']) {
    expect(btn(root, text).disabled).toBe(false);
  }
  input(root, 'set-llm-url').value = 'http://192.168.0.10:1234/v1';
  input(root, 'set-llm-model').value = 'qwen3';
  input(root, 'set-llm-budget').value = '30000';
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.setLlmSettings).toHaveBeenCalledWith('http://192.168.0.10:1234/v1', 'qwen3', 30000, false);
});

test('a successful save after a failed first load clears the load error', async () => {
  vi.mocked(api.getLlmSettings).mockRejectedValue('Datenbankfehler.');
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm());
  const root = await open();
  expect(root.querySelector('.error:not([hidden])')!.textContent).toBe('Datenbankfehler.');
  input(root, 'set-llm-budget').value = '30000';
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(root.querySelector('.error:not([hidden])')).toBeNull();
  expect(root.querySelector<HTMLElement>('.llm-result')!.textContent).toBe('Gespeichert.');
});

test('warning only for public host', async () => {
  let root = await open();
  expect(shown(root)).toBe(false);
  document.body.replaceChildren();
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm({ base_url: 'https://api.openai.com/v1', is_private: false }));
  root = await open();
  expect(shown(root)).toBe(true);
  document.body.replaceChildren();
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm({ base_url: null, is_private: false }));
  root = await open();
  expect(shown(root)).toBe(false);
});

test('key field never shows the stored key', async () => {
  let root = await open();
  expect(input(root, 'set-llm-key').type).toBe('password');
  expect(input(root, 'set-llm-key').placeholder).not.toBe('gespeichert');
  expect(btn(root, 'Schlüssel entfernen').hidden).toBe(true);
  document.body.replaceChildren();
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm({ has_api_key: true }));
  root = await open();
  expect(input(root, 'set-llm-key').value).toBe('');
  expect(input(root, 'set-llm-key').placeholder).toBe('gespeichert');
  vi.mocked(api.setLlmApiKey).mockResolvedValue(llm({ has_api_key: false }));
  btn(root, 'Schlüssel entfernen').click();
  await settle();
  expect(api.setLlmApiKey).toHaveBeenCalledWith(null);
  expect(input(root, 'set-llm-key').placeholder).not.toBe('gespeichert');
});

test('save sends settings and a typed key', async () => {
  const root = await open();
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm({ model: 'm2' }));
  vi.mocked(api.setLlmApiKey).mockResolvedValue(llm({ model: 'm2', has_api_key: true }));
  input(root, 'set-llm-model').value = 'm2';
  input(root, 'set-llm-key').value = 'sk-secret';
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.setLlmSettings).toHaveBeenCalledWith('http://192.168.0.10:1234/v1', 'm2', 30000, false);
  expect(api.setLlmApiKey).toHaveBeenCalledWith('sk-secret');
  expect(input(root, 'set-llm-key').value).toBe('');
  expect(input(root, 'set-llm-key').placeholder).toBe('gespeichert');
});

test('load models switches to a list and a pick sets the model', async () => {
  const root = await open();
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm());
  vi.mocked(api.listLlmModels).mockResolvedValue(['llama3', 'qwen3']);
  btn(root, 'Modelle laden').click();
  await settle();
  const select = root.querySelector<HTMLSelectElement>('#set-llm-model-select')!;
  expect(select.hidden).toBe(false);
  expect(input(root, 'set-llm-model').hidden).toBe(true);
  expect(root.querySelector('label[for="set-llm-model-select"]')).not.toBeNull();
  expect([...select.options].map((o) => o.value)).toEqual(['llama3', 'qwen3', '__other__']);
  expect(select.value).toBe('qwen3');
  select.value = 'llama3';
  select.dispatchEvent(new Event('change'));
  expect(input(root, 'set-llm-model').value).toBe('llama3');
  // „Anderes Modell“ brings the text field back.
  select.value = '__other__';
  select.dispatchEvent(new Event('change'));
  expect(select.hidden).toBe(true);
  expect(input(root, 'set-llm-model').hidden).toBe(false);
  expect(input(root, 'set-llm-model').value).toBe('llama3');
});

test('a saved model the server does not list stays selectable', async () => {
  const root = await open();
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm());
  vi.mocked(api.listLlmModels).mockResolvedValue(['llama3']);
  btn(root, 'Modelle laden').click();
  await settle();
  const select = root.querySelector<HTMLSelectElement>('#set-llm-model-select')!;
  expect([...select.options].map((o) => o.textContent)).toEqual(
    ['qwen3 (nicht in der Liste)', 'llama3', 'Anderes Modell eintragen …'],
  );
  expect(select.value).toBe('qwen3');
});

test('an empty model list keeps the text field', async () => {
  const root = await open();
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm());
  vi.mocked(api.listLlmModels).mockResolvedValue([]);
  btn(root, 'Modelle laden').click();
  await settle();
  expect(root.querySelector<HTMLSelectElement>('#set-llm-model-select')!.hidden).toBe(true);
  expect(root.querySelector('.llm-result')!.textContent).toContain('keine Modelle');
});

test('test connection shows result', async () => {
  const root = await open();
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm());
  vi.mocked(api.testLlmEndpoint).mockResolvedValueOnce({ code: 'legacy_text', params: { text: 'Verbindung steht: OK' } });
  btn(root, 'Verbindung testen').click();
  await settle();
  expect(root.querySelector('.llm-result')!.textContent).toBe('Verbindung steht: OK');
  vi.mocked(api.testLlmEndpoint).mockRejectedValueOnce('Der Endpunkt antwortet nicht.');
  btn(root, 'Verbindung testen').click();
  await settle();
  expect(root.querySelector('.error:not([hidden])')!.textContent).toBe('Der Endpunkt antwortet nicht.');
});

test('budget outside 5.000 to 200.000 is refused before saving', async () => {
  const root = await open();
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm({ char_budget: 5000 }));
  const submit = () => root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  for (const bad of ['4999', '200001', '0', 'viel']) {
    input(root, 'set-llm-budget').value = bad;
    submit();
    await settle();
    expect(root.querySelector('.error:not([hidden])')!.textContent)
      .toBe('Bitte ein Zeichenbudget von 5.000 bis 200.000 eingeben.');
  }
  expect(api.setLlmSettings).not.toHaveBeenCalled();
  input(root, 'set-llm-budget').value = '5000';
  submit();
  await settle();
  expect(api.setLlmSettings).toHaveBeenCalledWith('http://192.168.0.10:1234/v1', 'qwen3', 5000, false);
});

test('the thinking switch shows the saved value and is saved with the form', async () => {
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm({ no_thinking: true }));
  const root = await open();
  const box = input(root, 'set-llm-no-thinking');
  expect(box.checked).toBe(true);
  box.checked = false;
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm());
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.setLlmSettings).toHaveBeenCalledWith('http://192.168.0.10:1234/v1', 'qwen3', 30000, false);
  box.checked = true;
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.setLlmSettings).toHaveBeenLastCalledWith('http://192.168.0.10:1234/v1', 'qwen3', 30000, true);
});
