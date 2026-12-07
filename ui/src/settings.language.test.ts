import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { AccountSettings, AccountStatus, LanguageInfo } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      getStatus: m(), getLanguage: m(), setUiLanguage: m(), getAccountSettings: m(), getAccountAccess: m(), setMailLanguage: m(),
      getAttachmentSettings: m(), getInstructionsSettings: m(), getLlmSettings: m(),
      getIndexStatus: m(), onIndex: m(), onActivity: m(), getActivityUnseen: m(), markActivitySeen: m(),
    },
  };
});
vi.mock('./home', () => ({
  mountHome: vi.fn((root: HTMLElement) => {
    root.append(document.createElement('p'));
    return { update: vi.fn(), dispose: vi.fn() };
  }),
}));

const { api } = await import('./api');
const { createView } = await import('./view');
const { resetSettingsSelection } = await import('./settings');
const { mountAccountSettings } = await import('./settings/account');
const { setLanguage } = await import('./i18n');

const settle = () => new Promise((r) => setTimeout(r, 0));
const acc = (id: number, address: string) => ({ account_id: id, address, sync_state: 'idle' }) as AccountStatus;
const A = acc(7, 'anna@b.at');
const B = acc(8, 'bea@c.at');

const base = (over: Partial<AccountSettings> = {}): AccountSettings => ({
  display_name: null, smtp: null, signatures: [], allowed_recipients: [],
  folder_roles: [], folders: [], instructions: null, processed_keyword: false, draft_unread: false, draft_keyword: null, mail_language: null, ...over,
});
const info = (over: Partial<LanguageInfo>): LanguageInfo => ({ setting: 'system', effective: 'de', system: 'en', ...over });

beforeEach(() => {
  vi.resetAllMocks();
  resetSettingsSelection();
  setLanguage('de');
  document.body.replaceChildren();
  vi.mocked(api.getStatus).mockResolvedValue([A, B]);
  vi.mocked(api.getAccountSettings).mockResolvedValue(base());
  vi.mocked(api.getAccountAccess).mockResolvedValue([]);
  vi.mocked(api.getLanguage).mockResolvedValue(info({}));
  vi.mocked(api.getIndexStatus).mockResolvedValue({ mcp_url: null, mcp_error: null } as never);
  vi.mocked(api.onIndex).mockResolvedValue(() => {});
  vi.mocked(api.onActivity).mockResolvedValue(() => {});
  vi.mocked(api.getActivityUnseen).mockResolvedValue(0);
});
afterEach(() => setLanguage('de'));

async function openLanguagePage() {
  const app = document.createElement('div');
  document.body.append(app);
  const view = createView(app);
  view.show([A, B]);
  view.openSettings();
  await settle();
  app.querySelector<HTMLElement>('#set-nav-language')!.click();
  await settle();
  return app;
}

const languageSelect = (app: HTMLElement) => app.querySelector<HTMLSelectElement>('#set-ui-language')!;

test('the system option names the system language, the others their own names', async () => {
  const app = await openLanguagePage();
  const options = [...languageSelect(app).options].map((o) => [o.value, o.textContent]);
  expect(options).toEqual([['system', 'Systemsprache (English)'], ['de', 'Deutsch'], ['en', 'English']]);
  expect(languageSelect(app).value).toBe('system');
  expect(app.querySelector('label[for="set-ui-language"]')!.textContent).toBe('Sprache');
});

test('choosing English saves it, translates the frame and keeps page and account', async () => {
  const app = await openLanguagePage();
  // Account B chosen at the top, then the language page again.
  const switcher = app.querySelector<HTMLSelectElement>('#set-account-select')!;
  switcher.value = '8';
  switcher.dispatchEvent(new Event('change'));
  app.querySelector<HTMLElement>('#set-nav-language')!.click();
  expect(app.querySelector('h1')!.textContent).toBe('Einstellungen');

  vi.mocked(api.setUiLanguage).mockResolvedValue(info({ setting: 'en', effective: 'en' }));
  vi.mocked(api.getLanguage).mockResolvedValue(info({ setting: 'en', effective: 'en' }));
  languageSelect(app).value = 'en';
  languageSelect(app).dispatchEvent(new Event('change'));
  await settle();

  expect(api.setUiLanguage).toHaveBeenCalledWith('en');
  expect(app.querySelector('h1')!.textContent).toBe('Settings');
  expect(app.querySelector('#nav-settings')!.textContent).toBe('Settings');
  expect(app.querySelector('#nav-settings')!.getAttribute('aria-current')).toBe('page');
  expect(app.querySelector('#set-nav-language')!.getAttribute('aria-current')).toBe('page');
  expect(app.querySelector<HTMLSelectElement>('#set-account-select')!.value).toBe('8');
  expect(app.querySelector('#set-nav-8-connection')).not.toBeNull();
  expect(languageSelect(app).value).toBe('en');
  expect(app.querySelector('label[for="set-ui-language"]')!.textContent).toBe('Language');
});

test('a failed save keeps the language and shows the error', async () => {
  const app = await openLanguagePage();
  vi.mocked(api.setUiLanguage).mockRejectedValue('Nicht gespeichert.');
  languageSelect(app).value = 'en';
  languageSelect(app).dispatchEvent(new Event('change'));
  await settle();
  expect(app.querySelector('h1')!.textContent).toBe('Einstellungen');
  expect(app.textContent).toContain('Nicht gespeichert.');
});

test('the mail language select saves the choice, null for „like the interface“', async () => {
  const root = document.createElement('div');
  document.body.append(root);
  mountAccountSettings(root, { id: 7, address: 'anna@b.at' }, ['sender']);
  await settle();
  const select = root.querySelector<HTMLSelectElement>('#set-mail-language')!;
  expect([...select.options].map((o) => [o.value, o.textContent])).toEqual([
    ['', 'Wie die Oberfläche'], ['de', 'Deutsch'], ['en', 'English'],
  ]);
  expect(root.querySelector('label[for="set-mail-language"]')!.textContent).toBe('Sprache ausgehender Mails');

  vi.mocked(api.setMailLanguage).mockResolvedValue(base({ mail_language: 'en' }));
  select.value = 'en';
  select.dispatchEvent(new Event('change'));
  await settle();
  expect(api.setMailLanguage).toHaveBeenLastCalledWith(7, 'en');
  expect(root.querySelector<HTMLSelectElement>('#set-mail-language')!.value).toBe('en');

  vi.mocked(api.setMailLanguage).mockResolvedValue(base({ mail_language: null }));
  const again = root.querySelector<HTMLSelectElement>('#set-mail-language')!;
  again.value = '';
  again.dispatchEvent(new Event('change'));
  await settle();
  expect(api.setMailLanguage).toHaveBeenLastCalledWith(7, null);
});
