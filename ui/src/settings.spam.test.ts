import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { AccountStatus, LlmSettings, SpamSettings } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      ...real.api,
      getStatus: m(), getAccountSettings: m(), getAccountAccess: m(),
      getSpamSettings: m(), setSpamFilter: m(), setSpamSound: m(),
      getLlmSettings: m(), setLlmSettings: m(), setLlmApiKey: m(),
    },
  };
});

const { api } = await import('./api');
const { mountSpamSettings } = await import('./settings/account-spam');
const { createLlmSettings } = await import('./settings/llm');
const { mountSettings, resetSettingsSelection } = await import('./settings');
const { setLanguage } = await import('./i18n');

const settle = () => new Promise((r) => setTimeout(r, 0));

const spam = (over: Partial<SpamSettings> = {}): SpamSettings => ({
  enabled: false, endpoint_set: true, endpoint_private: true, junk_folder: 'INBOX.Spam', junk_is_inbox: false, sound: false, waiting: 0, ...over,
});

const llm = (over: Partial<LlmSettings> = {}): LlmSettings => ({
  base_url: 'https://api.example.com/v1', model: 'm', has_api_key: false, is_private: false, char_budget: 30000, no_thinking: false, ...over,
});

const NOTICE = 'Achtung: Der Endpunkt liegt nicht im eigenen Netz. Von neu eintreffenden Mails werden Absender, Betreff und der Anfang des Textes an diesen Dienst geschickt.';
const LLM_NOTICE = 'Achtung: Der Spam-Filter ist für mindestens ein Postfach eingeschaltet. Von neu eintreffenden Mails werden Absender, Betreff und der Anfang des Textes an diesen Dienst geschickt.';

type Switch = HTMLElement & { checked: boolean; disabled: boolean };

beforeEach(() => {
  vi.resetAllMocks();
  resetSettingsSelection();
  document.body.replaceChildren();
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam());
});
afterEach(() => setLanguage('de'));

async function open(s: SpamSettings = spam(), links = { llm: vi.fn(), folders: vi.fn() }) {
  vi.mocked(api.getSpamSettings).mockResolvedValue(s);
  const root = document.createElement('div');
  document.body.append(root);
  const dispose = mountSpamSettings(root, { id: 7, address: 'a@b.at' }, links.llm, links.folders);
  await settle();
  return { root, dispose, links };
}

const filterSwitch = (root: HTMLElement) => root.querySelector<Switch>('#set-spam-filter')!;
const soundSwitch = (root: HTMLElement) => root.querySelector<Switch>('#set-spam-sound')!;
const toggle = (sw: Switch) => {
  sw.checked = !sw.checked;
  sw.dispatchEvent(new Event('change'));
};
const btn = (root: HTMLElement, text: string) => [...root.querySelectorAll('button')].find((b) => b.textContent === text)!;
const alerts = (root: HTMLElement) =>
  [...root.querySelectorAll<HTMLElement>('.error[role="alert"]')].filter((e) => !e.hidden).map((e) => e.textContent);

test('loads the settings of the account and shows the switch with its label', async () => {
  const { root } = await open(spam({ enabled: true }));
  expect(api.getSpamSettings).toHaveBeenCalledWith(7);
  expect(root.querySelector('#set-spam-title')!.textContent).toBe('Spam-Filter');
  const sw = filterSwitch(root);
  expect(sw.textContent).toBe('Spam-Filter für dieses Postfach einschalten');
  expect(sw.checked).toBe(true);
  expect(sw.disabled).toBe(false);
});

test('without an endpoint the switch is disabled, says why and links to the language model page', async () => {
  const { root, links } = await open(spam({ endpoint_set: false, endpoint_private: false }));
  expect(filterSwitch(root).disabled).toBe(true);
  expect(root.textContent).toContain('Der Spam-Filter braucht einen Endpunkt und ein Modell. Bitte zuerst unter „Sprachmodell“ einrichten.');
  btn(root, 'Zu „Sprachmodell“').click();
  expect(links.llm).toHaveBeenCalled();
  expect(api.setSpamFilter).not.toHaveBeenCalled();
});

test('a filter that is on can be switched off also without an endpoint', async () => {
  const { root } = await open(spam({ enabled: true, endpoint_set: false }));
  expect(filterSwitch(root).disabled).toBe(false);
});

test('the switch calls setSpamFilter and shows the answer', async () => {
  const { root } = await open();
  vi.mocked(api.setSpamFilter).mockResolvedValue(spam({ enabled: true }));
  toggle(filterSwitch(root));
  await settle();
  expect(api.setSpamFilter).toHaveBeenCalledWith(7, true);
  expect(filterSwitch(root).checked).toBe(true);
  expect(alerts(root)).toEqual([]);
});

test('a refused switch goes back and shows the error in the section alert', async () => {
  const { root } = await open();
  vi.mocked(api.setSpamFilter).mockRejectedValue({ code: 'spam_no_endpoint' });
  toggle(filterSwitch(root));
  await settle();
  expect(filterSwitch(root).checked).toBe(false);
  expect(alerts(root)).toEqual(['Der Spam-Filter braucht einen Endpunkt und ein Modell: bitte zuerst unter „Sprachmodell“ einrichten.']);
});

test('the notice appears only for an endpoint that is not private', async () => {
  let { root } = await open(spam({ endpoint_private: true }));
  expect(root.textContent).not.toContain(NOTICE);
  document.body.replaceChildren();
  ({ root } = await open(spam({ endpoint_private: false })));
  expect(root.textContent).toContain(NOTICE);
  document.body.replaceChildren();
  ({ root } = await open(spam({ endpoint_set: false, endpoint_private: false })));
  expect(root.textContent).not.toContain(NOTICE);
});

test('the junk folder in use is named', async () => {
  const { root } = await open();
  expect(root.textContent).toContain('Verschoben wird in den Ordner INBOX.Spam.');
  expect(btn(root, 'Zu „Ordner“')).toBeUndefined();
});

test('without a junk folder the page asks to choose one on the folder page', async () => {
  const { root, links } = await open(spam({ junk_folder: null }));
  expect(root.textContent).toContain('Dieses Postfach hat keinen Spam-Ordner. Bitte auf der Seite „Ordner“ einen wählen; bis dahin verschiebt der Filter nichts.');
  btn(root, 'Zu „Ordner“').click();
  expect(links.folders).toHaveBeenCalled();
});

test('the inbox as junk folder is called a wrong choice', async () => {
  const { root } = await open(spam({ junk_folder: 'INBOX', junk_is_inbox: true }));
  expect(root.textContent).toContain('Als Spam-Ordner ist der Posteingang gewählt. Bitte auf der Seite „Ordner“ einen anderen wählen; bis dahin verschiebt der Filter nichts.');
  expect(root.textContent).not.toContain('Verschoben wird in den Ordner');
  expect(btn(root, 'Zu „Ordner“')).toBeDefined();
});

test('the page says what is and is not checked', async () => {
  const { root } = await open();
  expect(root.textContent).toContain('Geprüft werden nur neue Mails im Posteingang');
  expect(root.textContent).toContain('Mails von bekannten Absendern');
});

test('the sound switch is labelled as global and saves; a refusal puts it back', async () => {
  const { root } = await open(spam({ sound: false }));
  const sw = soundSwitch(root);
  expect(sw.textContent).toBe('Ton abspielen, wenn der Filter Mails verschiebt (gilt für alle Postfächer)');
  vi.mocked(api.setSpamSound).mockResolvedValue(undefined);
  toggle(sw);
  await settle();
  expect(api.setSpamSound).toHaveBeenCalledWith(true);
  expect(soundSwitch(root).checked).toBe(true);

  vi.mocked(api.setSpamSound).mockRejectedValue('Datenbankfehler.');
  toggle(soundSwitch(root));
  await settle();
  expect(soundSwitch(root).checked).toBe(true);
  expect(alerts(root)).toEqual(['Datenbankfehler.']);
});

test('a load error goes into the alert element', async () => {
  vi.mocked(api.getSpamSettings).mockRejectedValue('Datenbankfehler.');
  const root = document.createElement('div');
  mountSpamSettings(root, { id: 7, address: 'a@b.at' }, () => {}, () => {});
  await settle();
  expect(alerts(root)).toEqual(['Datenbankfehler.']);
});

test('a late answer after dispose is not shown', async () => {
  let answer!: (s: SpamSettings) => void;
  vi.mocked(api.getSpamSettings).mockImplementation(() => new Promise((r) => { answer = r; }));
  const root = document.createElement('div');
  const dispose = mountSpamSettings(root, { id: 7, address: 'a@b.at' }, () => {}, () => {});
  dispose();
  answer(spam());
  await settle();
  expect(root.children).toHaveLength(0);
});

test('the page is reached through the settings menu, and its links open the other pages', async () => {
  const acc = { account_id: 7, address: 'a@b.at', sync_state: 'idle' } as AccountStatus;
  vi.mocked(api.getStatus).mockResolvedValue([acc]);
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ junk_folder: null }));
  vi.mocked(api.getAccountSettings).mockResolvedValue({
    display_name: null, smtp: null, signatures: [], allowed_recipients: [], folder_roles: [], folders: [],
    instructions: null, processed_keyword: false, agent_keyword: null, mail_language: null,
  });
  const panel = document.createElement('div');
  document.body.append(panel);
  const s = mountSettings(panel);
  await settle();
  panel.querySelector<HTMLElement>('#set-nav-7-spam')!.click();
  await settle();
  expect(panel.querySelector('#set-page-title')!.textContent).toBe('Spam-Filter – a@b.at');
  btn(panel, 'Zu „Ordner“').click();
  await settle();
  expect(panel.querySelector('#set-page-title')!.textContent).toBe('Ordner – a@b.at');
  s.dispose();
});

test('a filter that is on with mails still waiting asks whether the language model is reachable', async () => {
  let { root } = await open(spam({ enabled: true, waiting: 3 }));
  const line = [...root.querySelectorAll<HTMLElement>('p.muted')].find((p) => p.textContent!.includes('warten'));
  expect(line?.textContent).toBe('3 Mails warten auf die Prüfung. Ist das Sprachmodell erreichbar?');
  document.body.replaceChildren();
  ({ root } = await open(spam({ enabled: true, waiting: 1 })));
  expect(root.textContent).toContain('1 Mail wartet auf die Prüfung. Ist das Sprachmodell erreichbar?');
});

test('no waiting line without waiting mails or with the filter off', async () => {
  let { root } = await open(spam({ enabled: true, waiting: 0 }));
  expect(root.textContent).not.toContain('Ist das Sprachmodell erreichbar?');
  document.body.replaceChildren();
  ({ root } = await open(spam({ enabled: false, waiting: 4 })));
  expect(root.textContent).not.toContain('Ist das Sprachmodell erreichbar?');
});

test('the account page is English', async () => {
  setLanguage('en');
  const { root } = await open(spam({ endpoint_private: false, junk_folder: null }));
  expect(root.querySelector('#set-spam-title')!.textContent).toBe('Spam filter');
  expect(filterSwitch(root).textContent).toBe('Turn on the spam filter for this mailbox');
  expect(root.textContent).toContain('Note: the endpoint is not on your own network. The sender, subject and start of the text of newly arriving mail are sent to this service.');
  expect(root.textContent).toContain('This mailbox has no spam folder. Please choose one on the “Folders” page; until then the filter moves nothing.');
  expect(soundSwitch(root).textContent).toBe('Play a sound when the filter moves mail (applies to all mailboxes)');
});

test('the waiting line is English', async () => {
  setLanguage('en');
  let { root } = await open(spam({ enabled: true, waiting: 1200 }));
  expect(root.textContent).toContain('1,200 mails are waiting to be checked. Is the language model reachable?');
  document.body.replaceChildren();
  ({ root } = await open(spam({ enabled: true, waiting: 1 })));
  expect(root.textContent).toContain('1 mail is waiting to be checked. Is the language model reachable?');
});

// --- the language model page ---

async function openLlm(ids: number[]) {
  const page = createLlmSettings(async () => ids);
  document.body.append(page.root);
  await settle();
  await settle();
  return page.root;
}
const llmNotice = (root: HTMLElement) => {
  const n = root.querySelector<HTMLElement>('.spam-notice')!;
  return !n.hidden && n.textContent === LLM_NOTICE;
};

test('language model page: the notice for a public endpoint while the filter is on for a mailbox', async () => {
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm());
  vi.mocked(api.getSpamSettings).mockImplementation(async (id) => spam({ enabled: id === 8 }));
  const root = await openLlm([7, 8]);
  expect(api.getSpamSettings).toHaveBeenCalledWith(7);
  expect(api.getSpamSettings).toHaveBeenCalledWith(8);
  expect(llmNotice(root)).toBe(true);
});

test('language model page: no notice while the filter is off everywhere', async () => {
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm());
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: false }));
  const root = await openLlm([7]);
  expect(llmNotice(root)).toBe(false);
});

test('language model page: a private endpoint asks nothing and shows no notice', async () => {
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm({ base_url: 'http://192.168.0.10:1234/v1', is_private: true }));
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: true }));
  const root = await openLlm([7]);
  expect(api.getSpamSettings).not.toHaveBeenCalled();
  expect(llmNotice(root)).toBe(false);
});

test('language model page: saving a public endpoint shows the notice', async () => {
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm({ base_url: 'http://192.168.0.10:1234/v1', is_private: true }));
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: true }));
  vi.mocked(api.setLlmSettings).mockResolvedValue(llm());
  const root = await openLlm([7]);
  expect(llmNotice(root)).toBe(false);
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await settle();
  await settle();
  expect(llmNotice(root)).toBe(true);
});

test('language model page: the notice is English', async () => {
  setLanguage('en');
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm());
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: true }));
  const root = await openLlm([7]);
  const n = root.querySelector<HTMLElement>('.spam-notice')!;
  expect(n.hidden).toBe(false);
  expect(n.textContent).toBe('Note: the spam filter is on for at least one mailbox. The sender, subject and start of the text of newly arriving mail are sent to this service.');
});

test('the spam texts have German and English entries without dashes', async () => {
  const { de } = await import('./i18n/de');
  const { en } = await import('./i18n/en');
  const keys = Object.keys(de).filter((k) => k.startsWith('spam.') || k === 'llm.spam_notice' || k === 'account.page_spam');
  expect(keys.length).toBeGreaterThan(8);
  for (const k of keys as (keyof typeof de)[]) {
    expect(en[k], k).toBeTruthy();
    expect(de[k], k).not.toMatch(/[–—]/);
    expect(en[k], k).not.toMatch(/[–—]/);
  }
});

test('language model page: the notice follows a filter switched on meanwhile on the spam page', async () => {
  const acc = { account_id: 7, address: 'a@b.at', sync_state: 'idle' } as AccountStatus;
  vi.mocked(api.getStatus).mockResolvedValue([acc]);
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm());
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: false, endpoint_private: false }));
  const panel = document.createElement('div');
  document.body.append(panel);
  const s = mountSettings(panel);
  await settle();
  panel.querySelector<HTMLElement>('#set-nav-llm')!.click();
  await settle();
  await settle();
  expect(llmNotice(panel)).toBe(false);

  panel.querySelector<HTMLElement>('#set-nav-7-spam')!.click();
  await settle();
  vi.mocked(api.setSpamFilter).mockResolvedValue(spam({ enabled: true, endpoint_private: false }));
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam({ enabled: true, endpoint_private: false }));
  toggle(filterSwitch(panel));
  await settle();

  panel.querySelector<HTMLElement>('#set-nav-llm')!.click();
  await settle();
  await settle();
  expect(llmNotice(panel)).toBe(true);
  s.dispose();
});

test('language model page: one failing account does not hide the notice of another', async () => {
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm());
  vi.mocked(api.getSpamSettings).mockImplementation(async (id) => {
    if (id === 7) throw 'Datenbankfehler.';
    return spam({ enabled: true });
  });
  const root = await openLlm([7, 8]);
  expect(llmNotice(root)).toBe(true);
});

test('language model page: when no account can be asked, a public endpoint shows the notice', async () => {
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm());
  vi.mocked(api.getSpamSettings).mockRejectedValue('Datenbankfehler.');
  let root = await openLlm([7, 8]);
  expect(llmNotice(root)).toBe(true);

  document.body.replaceChildren();
  const page = createLlmSettings(async () => { throw 'Datenbankfehler.'; });
  document.body.append(page.root);
  await settle();
  await settle();
  root = page.root;
  expect(llmNotice(root)).toBe(true);
});

test('language model page: no accounts, no notice', async () => {
  vi.mocked(api.getLlmSettings).mockResolvedValue(llm());
  const root = await openLlm([]);
  expect(llmNotice(root)).toBe(false);
});
