import { expect, test, vi } from 'vitest';
import type { AccountStatus } from './api';

const statusDispose = vi.fn();
const statusUpdate = vi.fn();
const agentsDispose = vi.fn();
const activityDispose = vi.fn();

vi.mock('./status', () => ({
  mountStatus: vi.fn((panel: HTMLElement) => {
    panel.append(Object.assign(document.createElement('p'), { textContent: 'status-inhalt' }));
    return { update: statusUpdate, dispose: statusDispose };
  }),
}));
vi.mock('./agents', () => ({ mountAgents: vi.fn(() => agentsDispose) }));
vi.mock('./activity', () => ({ mountActivity: vi.fn(() => activityDispose) }));

const { mountHome } = await import('./home');
const { mountStatus } = await import('./status');

const account = { account_id: 1, address: 'a@b.at' } as AccountStatus;

test('three regions with their labels, each mounted with its content', () => {
  const root = document.createElement('div');
  const onChanged = vi.fn();
  mountHome(root, [account], onChanged);
  expect(root.querySelector('section.home-status')!.getAttribute('aria-label')).toBe('Status');
  expect(root.querySelector('section.home-agents')!.getAttribute('aria-label')).toBe('Agents');
  expect(root.querySelector('aside.home-activity')!.getAttribute('aria-label')).toBe('Aktivität');
  expect(root.querySelector('.home-status')!.textContent).toContain('status-inhalt');
  expect(mountStatus).toHaveBeenCalledWith(expect.any(HTMLElement), [account], onChanged);
});

test('update reaches the status panel, dispose runs each child dispose once', () => {
  const root = document.createElement('div');
  const home = mountHome(root, [account], () => {});
  home.update([account, account]);
  expect(statusUpdate).toHaveBeenCalledWith([account, account]);
  home.dispose();
  home.dispose();
  expect(statusDispose).toHaveBeenCalledTimes(1);
  expect(agentsDispose).toHaveBeenCalledTimes(1);
  expect(activityDispose).toHaveBeenCalledTimes(1);
  expect(root.children.length).toBe(0);
});
