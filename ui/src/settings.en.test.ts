import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { AccountSettings, AccountStatus } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return { ...real, api: { ...real.api, getStatus: m(), getAccountSettings: m(), getAccountAccess: m() } };
});

const { api } = await import('./api');
const { mountSettings, resetSettingsSelection } = await import('./settings');
const { setLanguage } = await import('./i18n');

const settle = () => new Promise((r) => setTimeout(r, 0));
const acc = { account_id: 7, address: 'anna@b.at', sync_state: 'idle' } as AccountStatus;
const settings: AccountSettings = {
  display_name: null, smtp: null, signatures: [], allowed_recipients: [],
  folder_roles: [], folders: [], instructions: null, processed_keyword: false, agent_keyword: null, mail_language: null,
};

beforeEach(() => {
  vi.resetAllMocks();
  resetSettingsSelection();
  document.body.replaceChildren();
  vi.mocked(api.getStatus).mockResolvedValue([acc]);
  vi.mocked(api.getAccountSettings).mockResolvedValue(settings);
  vi.mocked(api.getAccountAccess).mockResolvedValue([{ client_id: 1, name: 'Claude Desktop', level: 1 }]);
});
afterEach(() => setLanguage('de'));

test('the settings menu and an account page are English', async () => {
  setLanguage('en');
  const panel = document.createElement('div');
  document.body.append(panel);
  const s = mountSettings(panel, () => {}, 'account:7:rights');
  await settle();
  const groups = [...panel.querySelectorAll('#set-nav-select optgroup')].map((g) => (g as HTMLOptGroupElement).label);
  expect(groups).toEqual(['General', 'Accounts', 'anna@b.at']);
  expect(panel.querySelector('#set-page-title')!.textContent).toBe('Permissions & recipients – anna@b.at');
  expect(panel.querySelector('#set-level-title')!.textContent).toBe('Agent permissions');
  expect(panel.querySelector<HTMLSelectElement>('#set-access-1')!.selectedOptions[0].textContent).toBe('1 Read only');
  s.dispose();
});

test('the agent keyword section is English', async () => {
  setLanguage('en');
  const panel = document.createElement('div');
  document.body.append(panel);
  const s = mountSettings(panel, () => {}, 'account:7:keyword');
  await settle();
  expect(panel.querySelector('#set-agent-kw-title')!.textContent).toBe('Keyword for agent mail');
  expect(panel.querySelector('label[for="set-agent-keyword"]')!.textContent).toBe('Keyword (empty: none)');
  expect(panel.textContent).toContain(
    'Thunderbird shows the keyword in colour once you create a tag with exactly this name there. Other mail programs may not show keywords. Gmail sent mail gets none.',
  );
  s.dispose();
});

test('the agent keyword texts have no dashes in either language', async () => {
  const { de } = await import('./i18n/de');
  const { en } = await import('./i18n/en');
  const keys = [
    'agent_keyword.title', 'agent_keyword.label', 'agent_keyword.what', 'agent_keyword.rules', 'agent_keyword.hint',
    'msg.agent_keyword_failed', 'msg.agent_keyword_invalid',
  ] as const;
  for (const k of keys) {
    expect(de[k], k).toBeTruthy();
    expect(en[k], k).toBeTruthy();
    expect(de[k], k).not.toMatch(/[–—]/);
    expect(en[k], k).not.toMatch(/[–—]/);
  }
});
