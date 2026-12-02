import { afterEach, expect, test, vi } from 'vitest';
import { setLanguage } from './i18n';
import { mountShell, type ShellPage } from './shell';

afterEach(() => setLanguage('de'));

function mount() {
  const app = document.createElement('div');
  const navigate = vi.fn();
  const shell = mountShell(app, { navigate });
  return { app, navigate, shell };
}

const labels = (app: HTMLElement) => [...app.querySelectorAll('.nav-link')].map((b) => b.firstChild?.textContent);
const current = (app: HTMLElement) => app.querySelector('.nav-link[aria-current="page"]')?.id;
const badge = (app: HTMLElement) => app.querySelector<HTMLElement>('#nav-activity-badge')!;

test('brand block, the four entries and no search entry', () => {
  const { app } = mount();
  expect(app.querySelector('.brand')!.textContent).toBe('MailbrainOSULZER');
  expect(labels(app)).toEqual(['Übersicht', 'Aktivität', 'Agents', 'Einstellungen']);
  expect(app.querySelector('nav')!.getAttribute('aria-label')).toBe('Hauptnavigation');
  expect(app.querySelector('.shell-main')).not.toBeNull();
});

test('clicking an entry asks to navigate; setPage marks the open one', () => {
  const { app, navigate, shell } = mount();
  expect(current(app)).toBe('nav-overview');
  app.querySelector<HTMLButtonElement>('#nav-agents')!.click();
  expect(navigate).toHaveBeenCalledWith('agents');
  for (const page of ['activity', 'settings'] satisfies ShellPage[]) {
    shell.setPage(page);
    expect(current(app)).toBe(`nav-${page}`);
  }
  expect(app.querySelectorAll('[aria-current="page"]').length).toBe(1);
});

test('the badge shows 99+ above 99 and keeps the real number in its label', () => {
  const { app, shell } = mount();
  shell.setBadge(99);
  expect(badge(app).textContent).toBe('99');
  shell.setBadge(1234);
  expect(badge(app).textContent).toBe('99+');
  expect(badge(app).getAttribute('aria-label')).toBe('1234 neue Agent-Aktionen');
});

test('the badge is hidden at 0 and shows the number', () => {
  const { app, shell } = mount();
  expect(badge(app).hidden).toBe(true);
  shell.setBadge(3);
  expect(badge(app).hidden).toBe(false);
  expect(badge(app).textContent).toBe('3');
  expect(badge(app).getAttribute('aria-label')).toBe('3 neue Agent-Aktionen');
  shell.setBadge(0);
  expect(badge(app).hidden).toBe(true);
  // The badge sits in the Activity entry and survives a label redraw.
  shell.setBadge(2);
  shell.setPage('agents');
  expect(app.querySelector('#nav-activity #nav-activity-badge')).not.toBeNull();
});

test('the footer shows the port of mcp_url, never a constant', () => {
  const { app, shell } = mount();
  const foot = app.querySelector<HTMLElement>('#shell-mcp')!;
  expect(foot.hidden).toBe(true);
  shell.setMcp('http://127.0.0.1:47600/mcp', null);
  expect(foot.hidden).toBe(false);
  expect(foot.textContent).toBe('MCP-Server läuft · Port 47600');
  shell.setMcp('http://127.0.0.1:47601/mcp', null);
  expect(foot.textContent).toBe('MCP-Server läuft · Port 47601');
  expect(foot.classList.contains('bad')).toBe(false);
});

test('the footer shows the error text instead when the server failed', () => {
  const { app, shell } = mount();
  shell.setMcp(null, { code: 'internal' });
  const foot = app.querySelector<HTMLElement>('#shell-mcp')!;
  expect(foot.classList.contains('bad')).toBe(true);
  expect(foot.textContent).not.toContain('Port');
  expect(foot.textContent!.length).toBeGreaterThan(0);
  shell.setMcp(null, null);
  expect(foot.textContent).toBe('MCP-Server läuft nicht');
});

test('a language switch relabels everything and keeps page, badge and footer', () => {
  const { app, shell } = mount();
  shell.setPage('settings');
  shell.setBadge(3);
  shell.setMcp('http://127.0.0.1:47600/mcp', null);
  setLanguage('en');
  expect(labels(app)).toEqual(['Overview', 'Activity', 'Agents', 'Settings']);
  expect(current(app)).toBe('nav-settings');
  expect(badge(app).textContent).toBe('3');
  expect(badge(app).getAttribute('aria-label')).toBe('3 new agent actions');
  expect(app.querySelector('#shell-mcp')!.textContent).toBe('MCP server running · port 47600');
});

test('dispose removes the shell and stops following the language', () => {
  const { app, shell } = mount();
  shell.dispose();
  expect(app.querySelector('.shell')).toBeNull();
  setLanguage('en');
  expect(app.children.length).toBe(0);
});
