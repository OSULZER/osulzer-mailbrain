import { beforeEach, expect, test, vi } from 'vitest';
import type { AccountSettings, AgentAccess } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  return {
    ...real,
    api: { ...real.api, getAccountSettings: vi.fn(), getAccountAccess: vi.fn(), setAccess: vi.fn() },
  };
});

const { api } = await import('./api');
const { mountAccountSettings } = await import('./settings/account');

const settle = () => new Promise((r) => setTimeout(r, 0));

const settings = (): AccountSettings => ({
  display_name: null, smtp: null, signatures: [], allowed_recipients: [], folder_roles: [], folders: [],
  instructions: null, processed_keyword: false, draft_unread: false, draft_keyword: null, mail_language: null,
});

const agent = (client_id: number, name: string, level: AgentAccess['level']): AgentAccess => ({ client_id, name, level });

async function open(agents: AgentAccess[]) {
  vi.mocked(api.getAccountSettings).mockResolvedValue(settings());
  vi.mocked(api.getAccountAccess).mockResolvedValue(agents);
  const root = document.createElement('div');
  document.body.replaceChildren(root);
  mountAccountSettings(root, { id: 7, address: 'a@b.at' }, ['level', 'recipients']);
  await settle();
  return root;
}

const selects = (root: HTMLElement) => [...root.querySelectorAll<HTMLSelectElement>('select')];
const alerts = (root: HTMLElement) =>
  [...root.querySelectorAll<HTMLElement>('.error[role="alert"]')].filter((e) => !e.hidden).map((e) => e.textContent);

function pick(select: HTMLSelectElement, value: string) {
  select.value = value;
  select.dispatchEvent(new Event('change', { bubbles: true }));
}

beforeEach(() => {
  vi.resetAllMocks();
});

test('lists_every_agent_with_its_level', async () => {
  const root = await open([agent(1, 'Claude Desktop', 2), agent(2, 'Cursor', 1)]);
  expect(api.getAccountAccess).toHaveBeenCalledWith(7);
  const rows = [...root.querySelectorAll('.access-row')];
  expect(rows.map((r) => r.querySelector('.access-name')!.textContent)).toEqual(['Claude Desktop', 'Cursor']);
  expect(selects(root).map((s) => s.value)).toEqual(['2', '1']);
});

const confirmBox = (root: HTMLElement) => root.querySelector<HTMLElement>('.confirm[role="group"]');
const confirmButton = (root: HTMLElement, text: string) =>
  [...confirmBox(root)!.querySelectorAll('button')].find((b) => b.textContent === text)!;

test('changing_a_level_below_full_calls_set_access_at_once', async () => {
  const root = await open([agent(1, 'Claude Desktop', 2), agent(2, 'Cursor', 1)]);
  vi.mocked(api.setAccess).mockResolvedValue();
  pick(selects(root)[1], '2');
  await settle();
  expect(confirmBox(root)).toBeNull();
  expect(api.setAccess).toHaveBeenCalledWith(2, 7, 2);
  expect(selects(root).map((s) => s.value)).toEqual(['2', '2']);
  expect(alerts(root)).toEqual([]);
});

test('raising_to_full_asks_first_and_saves_on_confirm', async () => {
  const root = await open([agent(1, 'Claude Desktop', 2), agent(2, 'Cursor', 1)]);
  vi.mocked(api.setAccess).mockResolvedValue();
  pick(selects(root)[1], '3');
  await settle();
  expect(api.setAccess).not.toHaveBeenCalled();
  expect(selects(root)[1].value).toBe('1');
  expect(confirmBox(root)!.getAttribute('aria-label')).toBe('Volle Rechte bestätigen');
  expect(confirmBox(root)!.textContent).toContain('Mails senden, verschieben, markieren und in den Papierkorb legen');
  confirmButton(root, 'Erhöhen').click();
  await settle();
  expect(api.setAccess).toHaveBeenCalledWith(2, 7, 3);
  expect(selects(root).map((s) => s.value)).toEqual(['2', '3']);
  expect(confirmBox(root)).toBeNull();
  expect(alerts(root)).toEqual([]);
});

test('cancelling_the_raise_keeps_the_level_and_saves_nothing', async () => {
  const root = await open([agent(1, 'Claude Desktop', 2)]);
  pick(selects(root)[0], '3');
  confirmButton(root, 'Abbrechen').click();
  await settle();
  expect(confirmBox(root)).toBeNull();
  expect(selects(root)[0].value).toBe('2');
  expect(api.setAccess).not.toHaveBeenCalled();
});

test('failure_restores_the_previous_value_and_shows_the_error', async () => {
  const root = await open([agent(1, 'Claude Desktop', 2)]);
  vi.mocked(api.setAccess).mockRejectedValue('Kein Zugriff.');
  pick(selects(root)[0], '0');
  await settle();
  expect(selects(root)[0].value).toBe('2');
  expect(selects(root)[0].disabled).toBe(false);
  expect(alerts(root)).toEqual(['Kein Zugriff.']);
});

test('no_agents_shows_the_hint', async () => {
  const root = await open([]);
  expect(selects(root)).toHaveLength(0);
  const nav = document.createElement('button');
  nav.id = 'nav-agents';
  const onNav = vi.fn();
  nav.addEventListener('click', onNav);
  document.body.append(nav);
  const link = [...root.querySelectorAll('button')].find((b) => b.textContent === 'Zu den Agents')!;
  expect(root.textContent).toContain('Noch kein Agent angelegt.');
  link.click();
  expect(onNav).toHaveBeenCalledTimes(1);
});
