import { beforeEach, expect, test, vi } from 'vitest';
import type { AccountSettings } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: { ...real.api, getAccountSettings: m(), getAccountAccess: m(), setDisplayName: m(), getAttachmentSettings: m(), getInstructionsSettings: m() },
  };
});

const { api } = await import('./api');
const { mountAccountSettings, ACCOUNT_PAGES } = await import('./settings/account');

const settle = () => new Promise((r) => setTimeout(r, 0));

const base = (over: Partial<AccountSettings> = {}): AccountSettings => ({
  display_name: 'Anna',
  smtp: { host: 'smtp.b.at', port: 465, security: 'tls' },
  signatures: [],
  allowed_recipients: [],
  folder_roles: [],
  folders: [],
  instructions: null,
  processed_keyword: false,
  draft_unread: false,
  draft_keyword: null,
  mail_language: null,
  ...over,
});

beforeEach(() => {
  vi.resetAllMocks();
  document.body.replaceChildren();
  vi.mocked(api.getAccountSettings).mockResolvedValue(base());
  vi.mocked(api.getAccountAccess).mockResolvedValue([]);
  vi.mocked(api.getAttachmentSettings).mockResolvedValue({
    max_mb: 25, save_dir: null, default_save_dir: 'C://x', cache_bytes: 0, cache_limit_bytes: 1,
  });
  vi.mocked(api.getInstructionsSettings).mockResolvedValue({ general: null });
});

const titles = (root: HTMLElement) => [...root.querySelectorAll('section')].map((s) => s.getAttribute('aria-labelledby'));

test('only mounts the given sections in order', async () => {
  const root = document.createElement('div');
  document.body.append(root);
  mountAccountSettings(root, { id: 7, address: 'anna@b.at' }, ['level', 'recipients']);
  await settle();
  expect(titles(root)).toEqual(['set-level-title', 'set-rcpt-title']);
  expect(root.querySelector('#set-smtp-title')).toBeNull();
});

test('a command answer re-renders only mounted sections', async () => {
  const root = document.createElement('div');
  document.body.append(root);
  mountAccountSettings(root, { id: 7, address: 'anna@b.at' }, ['sender', 'smtp']);
  await settle();
  const label = [...root.querySelectorAll('label')].find((l) => l.textContent === 'Anzeigename')!;
  const input = root.querySelector<HTMLInputElement>(`#${label.htmlFor}`)!;
  input.value = 'Neu';
  vi.mocked(api.setDisplayName).mockResolvedValue(base({ display_name: 'Neu', allowed_recipients: [{ id: 1, account_id: 7, entry: 'x@y.at', created_at: 1 }] }));
  input.closest('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  expect(api.setDisplayName).toHaveBeenCalledWith(7, 'Neu');
  const sections = titles(root);
  expect(sections).toHaveLength(2);
  expect(sections).not.toContain('set-level-title');
  expect(sections).not.toContain('set-rcpt-title');
});

test('ACCOUNT_PAGES covers every section once', () => {
  const all = ACCOUNT_PAGES.flatMap((p) => p.sections);
  expect([...all].sort()).toEqual(
    ['drafts', 'folders', 'instructions', 'keyword', 'level', 'recipients', 'sender', 'signatures', 'smtp'],
  );
  expect(new Set(all).size).toBe(all.length);
  expect(ACCOUNT_PAGES.map((p) => p.id)).toEqual(['connection', 'rights', 'signatures', 'folders', 'instructions', 'style', 'keyword']);
});
