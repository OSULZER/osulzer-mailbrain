import type { UiMessage } from './api';
import { el } from './dom';
import { messageText, onLanguageChange, t } from './i18n';
import type { Key } from './i18n/de';

export type ShellPage = 'overview' | 'activity' | 'agents' | 'settings';

export interface NavHandlers {
  /** An entry of the sidebar was clicked (also the entry that is open already). */
  navigate(page: ShellPage): void;
}

export interface Shell {
  /** The content area; the page modules mount into it. */
  main: HTMLElement;
  /** Marks the entry of the open page. */
  setPage(page: ShellPage): void;
  /** The number of new agent actions next to "Activity"; 0 hides the badge. */
  setBadge(n: number): void;
  /** The footer: the MCP server's address (only its port is shown) or why it does not run. */
  setMcp(url: string | null, error: UiMessage | null): void;
  /** Stops following the language and removes the shell. */
  dispose(): void;
}

const ENTRIES: { page: ShellPage; label: Key }[] = [
  { page: 'overview', label: 'shell.nav_overview' },
  { page: 'activity', label: 'shell.nav_activity' },
  { page: 'agents', label: 'shell.nav_agents' },
  { page: 'settings', label: 'shell.nav_settings' },
];

/** The port of the server's URL; dev builds do not use the release port, so it is never a constant. */
function portOf(url: string): string {
  try {
    return new URL(url).port || url;
  } catch {
    return url;
  }
}

/**
 * The frame of the app with at least one account: brand, the four pages, the server state, and
 * the content area. Its labels follow the language by themselves; the open page stays.
 */
export function mountShell(app: HTMLElement, nav: NavHandlers): Shell {
  let page: ShellPage = 'overview';
  let badge = 0;
  let mcp: { url: string | null; error: UiMessage | null } | null = null;

  const root = el('div', 'shell');
  const side = el('nav', 'sidebar');

  const logo = el('span', 'brand-logo');
  logo.setAttribute('aria-hidden', 'true');
  const name = el('div', 'brand-name', 'Mailbrain');
  name.append(el('small', undefined, 'OSULZER'));
  const brand = el('div', 'brand');
  brand.append(logo, name);

  const list = el('ul', 'nav-list');
  const links = new Map<ShellPage, HTMLButtonElement>();
  for (const entry of ENTRIES) {
    const b = el('button', 'nav-link');
    b.type = 'button';
    b.id = `nav-${entry.page}`;
    b.addEventListener('click', () => nav.navigate(entry.page));
    links.set(entry.page, b);
    const li = el('li');
    li.append(b);
    list.append(li);
  }
  const badgeEl = el('span', 'nav-badge');
  badgeEl.id = 'nav-activity-badge';
  badgeEl.setAttribute('role', 'img');

  const foot = el('div', 'sidebar-foot');
  foot.id = 'shell-mcp';
  const dot = el('span', 'mcp-dot');
  dot.setAttribute('aria-hidden', 'true');
  const footText = el('span');
  foot.append(dot, footText);
  foot.hidden = true;

  side.append(brand, list, foot);
  const main = el('div', 'shell-main');
  root.append(side, main);
  app.replaceChildren(root);

  function draw(): void {
    side.setAttribute('aria-label', t('shell.nav_label'));
    for (const entry of ENTRIES) {
      const b = links.get(entry.page)!;
      b.textContent = t(entry.label);
      if (entry.page === page) b.setAttribute('aria-current', 'page');
      else b.removeAttribute('aria-current');
    }
    badgeEl.hidden = badge <= 0;
    badgeEl.textContent = badge > 99 ? '99+' : String(badge);
    badgeEl.setAttribute('aria-label', t('shell.badge_label', { n: badge }));
    // Re-attached after the label text was replaced.
    links.get('activity')!.append(badgeEl);

    foot.hidden = mcp === null;
    if (mcp) {
      const running = mcp.error === null && mcp.url !== null;
      foot.classList.toggle('bad', !running);
      footText.textContent = mcp.error
        ? messageText(mcp.error)
        : mcp.url
          ? t('shell.mcp_running', { port: portOf(mcp.url) })
          : t('shell.mcp_off');
    }
  }
  draw();
  const offLanguage = onLanguageChange(draw);

  return {
    main,
    setPage(next) {
      page = next;
      draw();
    },
    setBadge(n) {
      badge = n;
      draw();
    },
    setMcp(url, error) {
      mcp = { url, error };
      draw();
    },
    dispose() {
      offLanguage();
      root.remove();
    },
  };
}
