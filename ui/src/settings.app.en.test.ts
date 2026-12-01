import { afterEach, expect, test, vi } from 'vitest';
import type { AttachmentSettings, LlmSettings, StyleSettings } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      ...real.api,
      getAttachmentSettings: m(), getLlmSettings: m(), getStyleSettings: m(), onStyleChanged: m(), onActivity: m(),
    },
  };
});

const { api } = await import('./api');
const { createAttachmentSettings } = await import('./settings/app');
const { createLlmSettings } = await import('./settings/llm');
const { mountStyleSettings } = await import('./settings/style');
const { setLanguage } = await import('./i18n');

const settle = () => new Promise((r) => setTimeout(r, 0));
afterEach(() => setLanguage('de'));

test('the attachments page is English', async () => {
  setLanguage('en');
  vi.mocked(api.getAttachmentSettings).mockResolvedValue({
    max_mb: 20, save_dir: null, default_save_dir: '/x', cache_bytes: 0, cache_limit_bytes: 1024,
  } as AttachmentSettings);
  const page = createAttachmentSettings();
  document.body.replaceChildren(page.root);
  await settle();
  expect(page.root.querySelector('#set-att-title')!.textContent).toBe('Attachments');
  expect([...page.root.querySelectorAll('button')].map((b) => b.textContent)).toContain('Clear cache');
  page.dispose();
});

test('the language model page is English', async () => {
  setLanguage('en');
  vi.mocked(api.getLlmSettings).mockResolvedValue({
    base_url: null, model: null, char_budget: 40000, has_api_key: true, is_private: true, no_thinking: false,
  } as LlmSettings);
  const page = createLlmSettings();
  document.body.replaceChildren(page.root);
  await settle();
  expect(page.root.querySelector('#set-llm-title')!.textContent).toBe('Language model');
  expect(page.root.querySelector<HTMLInputElement>('#set-llm-key')!.placeholder).toBe('saved');
  expect([...page.root.querySelectorAll('button')].map((b) => b.textContent)).toContain('Test connection');
  page.dispose();
});

test('the writing style page is English', async () => {
  setLanguage('en');
  vi.mocked(api.onStyleChanged).mockImplementation(async () => () => {});
  vi.mocked(api.getStyleSettings).mockResolvedValue({
    generator: 'endpoint', endpoint_ready: true, guides: [], jobs: [],
  } as StyleSettings);
  const root = document.createElement('div');
  document.body.replaceChildren(root);
  const dispose = mountStyleSettings(root, { id: 7, address: 'anna@b.at' });
  await settle();
  expect([...root.querySelectorAll('h3')].map((h) => h.textContent)).toEqual(['Formal', 'Informal (first name)']);
  expect(root.textContent).toContain('not generated yet');
  expect([...root.querySelectorAll('button')].map((b) => b.textContent)).toContain('Generate both');
  dispose();
});
