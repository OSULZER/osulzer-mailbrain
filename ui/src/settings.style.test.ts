import { beforeEach, expect, test, vi } from 'vitest';
import type { JobProgress, JobView, StyleGuide, StyleSettings } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      ...real.api,
      getStyleSettings: m(), setStyleGenerator: m(), saveStyleGuideText: m(), resetStyleGuideEdit: m(),
      generateStyleGuides: m(), onStyleChanged: m(), onActivity: m(),
    },
  };
});

const { api } = await import('./api');
const { elapsedText, mountStyleSettings, progressText } = await import('./settings/style');

const settle = () => new Promise((r) => setTimeout(r, 0));
const NOON = Date.UTC(2026, 10, 24, 12) / 1000;

const guide = (over: Partial<StyleGuide> = {}): StyleGuide => ({
  account_id: 7, register: 'formal', text: '## Anrede', source: 'endpoint', model: 'qwen3-30b',
  sample_count: 38, generated_at: NOON, edited_by_user: false, updated_at: NOON, ...over,
});

const settings = (over: Partial<StyleSettings> = {}): StyleSettings => ({
  generator: 'endpoint', endpoint_ready: true,
  guides: [guide(), guide({ register: 'personal', text: 'du', source: 'manual', edited_by_user: true, sample_count: 22 })],
  jobs: [], ...over,
});

let styleChanged: (id: number) => void = () => {};

beforeEach(() => {
  vi.resetAllMocks();
  document.body.replaceChildren();
  vi.mocked(api.getStyleSettings).mockResolvedValue(settings());
  vi.mocked(api.onStyleChanged).mockImplementation(async (cb) => {
    styleChanged = cb;
    return () => {};
  });
});

async function open(openLlm = () => {}) {
  const root = document.createElement('div');
  document.body.append(root);
  const dispose = mountStyleSettings(root, { id: 7, address: 'anna@b.at' }, openLlm);
  await settle();
  return { root, dispose };
}

const btn = (root: HTMLElement, text: string, n = 0) =>
  [...root.querySelectorAll('button')].filter((b) => b.textContent === text)[n];
const area = (root: HTMLElement, reg: string) => root.querySelector<HTMLTextAreaElement>(`#set-style-${reg}`)!;
const metas = (root: HTMLElement) => [...root.querySelectorAll('.style-meta')].map((m) => m.textContent);
const alerts = (root: HTMLElement) =>
  [...root.querySelectorAll<HTMLElement>('.error[role="alert"]')].filter((e) => !e.hidden).map((e) => e.textContent);

test('shows both guides with meta lines', async () => {
  const { root } = await open();
  expect([...root.querySelectorAll('h3')].map((h) => h.textContent)).toEqual(['Formell', 'Persönlich']);
  expect(metas(root)).toEqual(['erzeugt 24.11.2026 · 38 Mails · qwen3-30b', 'von dir bearbeitet · 22 Mails']);
  expect(area(root, 'formal').value).toBe('## Anrede');
  expect(root.querySelector<HTMLInputElement>('input[type=radio][value=endpoint]')!.checked).toBe(true);
  expect(root.textContent).toContain('Erzeugt über');
  expect(root.textContent).toContain('Sprachmodell-Endpunkt');
  expect(root.textContent).toContain('Verbundener Agent');
  expect(root.textContent).toContain('von 10.000 Zeichen');
});

test('no guide yet shows one button for both', async () => {
  vi.mocked(api.getStyleSettings).mockResolvedValue(settings({ guides: [] }));
  vi.mocked(api.generateStyleGuides).mockResolvedValue(settings({ guides: [] }));
  const { root } = await open();
  expect(metas(root)).toEqual(['noch nicht erzeugt', 'noch nicht erzeugt']);
  expect(btn(root, 'Neu erzeugen')).toBeUndefined();
  btn(root, 'Beide erzeugen').click();
  await settle();
  expect(api.generateStyleGuides).toHaveBeenCalledWith(7, ['formal', 'personal'], false);
});

test('shows the job line', async () => {
  vi.mocked(api.getStyleSettings).mockResolvedValue(settings({
    jobs: [
      { register: 'formal', state: 'running', message: null, progress: null },
      { register: 'personal', state: 'error', message: { code: 'generate_too_few', params: { found: 3 } }, progress: null },
    ],
  }));
  const { root } = await open();
  const lines = [...root.querySelectorAll('.style-job')].map((j) => j.textContent);
  expect(lines).toEqual(['läuft …', 'Fehler: Zu wenige Mails dieser Art (3 gefunden)']);
  expect(root.querySelectorAll('wa-progress-bar[indeterminate]')).toHaveLength(1);
});

const progress = (over: Partial<JobProgress> = {}): JobProgress => ({
  phase: 'reading', started_ms: Date.now() - 102_000, mails: 87, chars: 120000, thinking_chars: 0, answer_chars: 0, ...over,
});

test('progress text per phase', () => {
  const job = (p: JobProgress): JobView => ({ register: 'formal', state: 'running', message: null, progress: p });
  expect(progressText(job(progress({ phase: 'queued', started_ms: null })))).toBe('Wartet, bis die andere Anleitung fertig ist …');
  expect(progressText(job(progress({ phase: 'collecting' })))).toBe('Gesendete Mails werden ausgewählt …');
  expect(progressText(job(progress()))).toBe('Das Modell liest 87 Mails (120.000 Zeichen) …');
  expect(progressText(job(progress({ phase: 'writing', thinking_chars: 40 })))).toBe('Das Modell denkt nach (40 Zeichen) …');
  expect(progressText(job(progress({ phase: 'writing', thinking_chars: 40, answer_chars: 312 }))))
    .toBe('Das Modell schreibt die Anleitung: 312 Zeichen …');
  expect(elapsedText(0, 102_400)).toBe('1:42');
  expect(elapsedText(5_000, 0)).toBe('0:00');
});

test('progress updates only the job line and keep the typed text', async () => {
  const running = (p: JobProgress) => settings({
    jobs: [{ register: 'formal', state: 'running', message: null, progress: p }],
  });
  vi.mocked(api.getStyleSettings).mockResolvedValue(running(progress()));
  const { root } = await open();
  expect(root.querySelector('.style-job-line')!.textContent).toMatch(/liest 87 Mails .* · 1:4\d$/);
  expect(root.querySelector('.style-job-hint')).not.toBeNull();
  const a = area(root, 'personal');
  a.focus();
  a.value = 'du, getippt';
  a.dispatchEvent(new Event('input'));
  vi.mocked(api.getStyleSettings).mockResolvedValue(running(progress({ phase: 'writing', answer_chars: 500 })));
  styleChanged(7);
  await settle();
  expect(root.querySelector('.style-job-line')!.textContent).toContain('schreibt die Anleitung: 500 Zeichen');
  expect(root.querySelector('.style-job-hint')).toBeNull();
  // Same textarea element, still focused, text untouched.
  expect(area(root, 'personal')).toBe(a);
  expect(document.activeElement).toBe(a);
  expect(a.value).toBe('du, getippt');
});

test('save marks edited', async () => {
  const { root } = await open();
  const saved = settings({ guides: [guide({ text: 'neu', edited_by_user: true, source: 'manual' }), settings().guides[1]] });
  vi.mocked(api.saveStyleGuideText).mockResolvedValue(saved);
  area(root, 'formal').value = 'neu';
  area(root, 'formal').dispatchEvent(new Event('input'));
  btn(root, 'Speichern', 0).click();
  await settle();
  expect(api.saveStyleGuideText).toHaveBeenCalledWith(7, 'formal', 'neu');
  expect(metas(root)[0]).toBe('von dir bearbeitet · 38 Mails');
});

test('a save error is shown although a reload ran meanwhile', async () => {
  const { root } = await open();
  let fail!: (e: unknown) => void;
  vi.mocked(api.saveStyleGuideText).mockImplementationOnce(() => new Promise((_, rej) => { fail = rej; }));
  btn(root, 'Speichern', 0).click();
  styleChanged(7);
  await settle();
  fail('Die Anleitung ist zu lang.');
  await settle();
  expect(alerts(root)).toEqual(['Die Anleitung ist zu lang.']);
});

test('regenerate edited asks first', async () => {
  vi.mocked(api.generateStyleGuides).mockResolvedValue(settings());
  const { root } = await open();
  btn(root, 'Neu erzeugen', 1).click();
  expect(root.textContent).toContain('Deine Änderungen an der persönlichen Anleitung gehen verloren. Neu erzeugen?');
  expect(api.generateStyleGuides).not.toHaveBeenCalled();
  btn(root, 'Abbrechen').click();
  expect(root.textContent).not.toContain('gehen verloren');
  expect(api.generateStyleGuides).not.toHaveBeenCalled();
});

test('regenerating an edited guide does not reset the mark before the job', async () => {
  vi.mocked(api.generateStyleGuides).mockResolvedValue(settings());
  const { root } = await open();
  btn(root, 'Neu erzeugen', 1).click();
  btn(root, 'Ja').click();
  await settle();
  expect(api.resetStyleGuideEdit).not.toHaveBeenCalled();
  expect(api.generateStyleGuides).toHaveBeenCalledWith(7, ['personal'], true);
});

test('a refused start keeps the typed text', async () => {
  vi.mocked(api.generateStyleGuides).mockRejectedValue('Diese Anleitung wird gerade erstellt.');
  const { root } = await open();
  area(root, 'personal').value = 'du, getippt';
  area(root, 'personal').dispatchEvent(new Event('input'));
  btn(root, 'Neu erzeugen', 1).click();
  btn(root, 'Ja').click();
  await settle();
  expect(area(root, 'personal').value).toBe('du, getippt');
  expect(root.querySelector('.error:not([hidden])')!.textContent).toContain('wird gerade erstellt');
});

test('a started job drops the typed text', async () => {
  vi.mocked(api.generateStyleGuides).mockResolvedValue(settings());
  const { root } = await open();
  area(root, 'personal').value = 'du, getippt';
  area(root, 'personal').dispatchEvent(new Event('input'));
  btn(root, 'Neu erzeugen', 1).click();
  btn(root, 'Ja').click();
  await settle();
  expect(area(root, 'personal').value).toBe('du');
});

test('unedited guide regenerates without asking', async () => {
  vi.mocked(api.generateStyleGuides).mockResolvedValue(settings());
  const { root } = await open();
  btn(root, 'Neu erzeugen', 0).click();
  await settle();
  expect(api.generateStyleGuides).toHaveBeenCalledWith(7, ['formal'], false);
});

test('agent mode shows copy prompt after confirm', async () => {
  vi.mocked(api.getStyleSettings).mockResolvedValue(settings({ generator: 'agent' }));
  vi.mocked(api.resetStyleGuideEdit).mockResolvedValue(settings({ generator: 'agent' }));
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
  const { root } = await open();
  btn(root, 'Neu erzeugen', 1).click();
  btn(root, 'Ja').click();
  await settle();
  expect(api.resetStyleGuideEdit).toHaveBeenCalledWith(7, 'personal');
  expect(api.generateStyleGuides).not.toHaveBeenCalled();
  const prompt = root.querySelector<HTMLElement>('#set-style-prompt')!;
  expect(prompt.textContent).toBe('Erstelle mit Mailbrain meine Schreibanleitungen für anna@b.at.');
  btn(root, 'Kopieren').click();
  await settle();
  expect(writeText).toHaveBeenCalledWith('Erstelle mit Mailbrain meine Schreibanleitungen für anna@b.at.');
});

test('endpoint not ready disables generate and links to llm page', async () => {
  vi.mocked(api.getStyleSettings).mockResolvedValue(settings({ endpoint_ready: false }));
  const openLlm = vi.fn();
  const { root } = await open(openLlm);
  expect(btn(root, 'Neu erzeugen', 0).disabled).toBe(true);
  expect(btn(root, 'Neu erzeugen', 1).disabled).toBe(true);
  expect(root.textContent).toContain('Zuerst unter Einstellungen → Sprachmodelle einen Server und ein Modell für den Schreibstil wählen.');
  root.querySelector<HTMLButtonElement>('#set-style-open-llm')!.click();
  expect(openLlm).toHaveBeenCalled();
});

test('changing the generator saves it', async () => {
  vi.mocked(api.setStyleGenerator).mockResolvedValue(settings({ generator: 'agent' }));
  const { root } = await open();
  const agent = root.querySelector<HTMLInputElement>('input[type=radio][value=agent]')!;
  agent.checked = true;
  agent.dispatchEvent(new Event('change'));
  await settle();
  expect(api.setStyleGenerator).toHaveBeenCalledWith(7, 'agent');
  expect(root.querySelector<HTMLInputElement>('input[type=radio][value=agent]')!.checked).toBe(true);
});

test('style-changed reloads and keeps draft', async () => {
  const { root } = await open();
  area(root, 'formal').value = 'halb getippt';
  area(root, 'formal').dispatchEvent(new Event('input'));
  vi.mocked(api.getStyleSettings).mockResolvedValue(settings({
    guides: [guide({ text: 'neu erzeugt', sample_count: 40 }), settings().guides[1]],
  }));
  styleChanged(99);
  await settle();
  expect(api.getStyleSettings).toHaveBeenCalledTimes(1);
  styleChanged(7);
  await settle();
  expect(api.getStyleSettings).toHaveBeenCalledTimes(2);
  expect(metas(root)[0]).toBe('erzeugt 24.11.2026 · 40 Mails · qwen3-30b');
  expect(area(root, 'formal').value).toBe('halb getippt');
  expect(area(root, 'personal').value).toBe('du');
});

test('untouched textarea follows a regenerated guide', async () => {
  const { root } = await open();
  vi.mocked(api.getStyleSettings).mockResolvedValue(settings({
    guides: [guide({ text: 'neu erzeugt' }), settings().guides[1]],
  }));
  styleChanged(7);
  await settle();
  expect(area(root, 'formal').value).toBe('neu erzeugt');
  vi.mocked(api.saveStyleGuideText).mockResolvedValue(settings());
  btn(root, 'Speichern', 0).click();
  await settle();
  expect(api.saveStyleGuideText).toHaveBeenCalledWith(7, 'formal', 'neu erzeugt');
});

test('an agent save shows up through the style-changed event', async () => {
  const { root } = await open();
  vi.mocked(api.getStyleSettings).mockResolvedValue(settings({
    guides: [guide({ text: 'vom Agenten', source: 'agent' }), settings().guides[1]],
  }));
  styleChanged(7);
  await settle();
  expect(area(root, 'formal').value).toBe('vom Agenten');
});

test('the style page does not listen to activity events', async () => {
  await open();
  expect(api.onActivity).not.toHaveBeenCalled();
});

test('style-changed of another account does not reload', async () => {
  await open();
  styleChanged(8);
  await settle();
  expect(api.getStyleSettings).toHaveBeenCalledTimes(1);
});

test('a style-changed reload with unchanged settings keeps the textarea and caret', async () => {
  const { root } = await open();
  const before = area(root, 'formal');
  before.focus();
  before.value = '## Anrede und mehr';
  before.dispatchEvent(new Event('input'));
  before.setSelectionRange(3, 7);
  styleChanged(7);
  await settle();
  expect(api.getStyleSettings).toHaveBeenCalledTimes(2);
  const after = area(root, 'formal');
  expect(after).toBe(before);
  expect([after.selectionStart, after.selectionEnd]).toEqual([3, 7]);
  expect(document.activeElement).toBe(after);
});

test('a reload with changed settings keeps the caret of the focused textarea', async () => {
  const { root } = await open();
  const before = area(root, 'formal');
  before.focus();
  before.value = '## Anrede und mehr';
  before.dispatchEvent(new Event('input'));
  before.setSelectionRange(3, 7);
  vi.mocked(api.getStyleSettings).mockResolvedValue(settings({
    jobs: [{ register: 'personal', state: 'running', message: null, progress: null }],
  }));
  styleChanged(7);
  await settle();
  const after = area(root, 'formal');
  expect(after.value).toBe('## Anrede und mehr');
  expect(document.activeElement).toBe(after);
  expect([after.selectionStart, after.selectionEnd]).toEqual([3, 7]);
});

test('missing clipboard shows an error', async () => {
  vi.mocked(api.getStyleSettings).mockResolvedValue(settings({ generator: 'agent' }));
  vi.mocked(api.resetStyleGuideEdit).mockResolvedValue(settings({ generator: 'agent' }));
  Object.defineProperty(navigator, 'clipboard', { value: undefined, configurable: true });
  const { root } = await open();
  btn(root, 'Neu erzeugen', 1).click();
  btn(root, 'Ja').click();
  await settle();
  btn(root, 'Kopieren').click();
  await settle();
  expect(root.querySelector('.error:not([hidden])')!.textContent).toContain('Kopieren nicht möglich');
});

test('agent mode shows the English prompt with the address in an English UI', async () => {
  const { setLanguage } = await import('./i18n');
  setLanguage('en');
  try {
    vi.mocked(api.getStyleSettings).mockResolvedValue(settings({ generator: 'agent' }));
    vi.mocked(api.resetStyleGuideEdit).mockResolvedValue(settings({ generator: 'agent' }));
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const { root } = await open();
    btn(root, 'Regenerate', 1).click();
    btn(root, 'Yes').click();
    await settle();
    const expected = 'Use Mailbrain to create my writing style guides for anna@b.at.';
    expect(root.querySelector('#set-style-prompt')!.textContent).toBe(expected);
    btn(root, 'Copy').click();
    await settle();
    expect(writeText).toHaveBeenCalledWith(expected);
  } finally {
    setLanguage('de');
  }
});
