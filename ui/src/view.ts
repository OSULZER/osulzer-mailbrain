import { type AccountStatus, api } from './api';
import { mountActivity } from './activity';
import { mountAgents } from './agents';
import { el, subscribe } from './dom';
import { mountHome, type Home } from './home';
import { onLanguageChange, t } from './i18n';
import type { Key } from './i18n/de';
import { mountSettings, type SettingsPageId, type SettingsPanel } from './settings';
import { mountShell, type Shell, type ShellPage } from './shell';
import { mountWizard } from './wizard';

export interface View {
  /** Shows the first-start wizard without accounts, else the shell with the current page. */
  show(accounts: AccountStatus[]): void;
  /** Loads the current status from the backend and shows it. */
  refresh(): Promise<void>;
  /** Switches to the settings page (needs at least one account). */
  openSettings(): void;
  /** Switches back to the overview. */
  openHome(): void;
  /** Draws the current page again (after a language switch); the open settings page and account stay. */
  rerender(): void;
}

type Page = 'wizard' | ShellPage;

const TITLES: Record<ShellPage, Key> = {
  overview: 'shell.nav_overview',
  activity: 'shell.nav_activity',
  agents: 'shell.nav_agents',
  settings: 'shell.nav_settings',
};

/** Switches `app` between the first-start wizard (no account) and the shell with its pages. */
export function createView(app: HTMLElement): View {
  let page: Page | null = null;
  let shell: Shell | null = null;
  let stopShellFeeds: (() => void) | null = null;
  let home: Home | null = null;
  let settings: SettingsPanel | null = null;
  let disposePage: (() => void) | null = null;
  let disposeWizard: (() => void) | null = null;
  /** The settings page left last; reopening Settings continues there. */
  let settingsPage: SettingsPageId | undefined;
  let latest: AccountStatus[] = [];

  // After adding or removing an account the backend is asked again: a snapshot returned by a
  // command or an earlier event can be stale.
  const refresh = async (): Promise<void> => {
    show(await api.getStatus());
  };
  const changed = (): void => {
    refresh().catch(() => {
      // The next `status-changed` event brings the view up to date.
    });
  };

  /** Runs the dispose of whatever page is mounted (the status poll stops with the overview). */
  function unmountPage(): void {
    home?.dispose();
    if (settings) {
      settingsPage = settings.currentPage();
      settings.dispose();
    }
    disposePage?.();
    home = null;
    settings = null;
    disposePage = null;
    disposeWizard?.();
    disposeWizard = null;
    shell?.main.replaceChildren();
    page = null;
  }

  /** The agent actions the user has not seen yet; the Activity page itself keeps them at zero. */
  function refreshBadge(): void {
    if (page === 'activity') return;
    api.getActivityUnseen().then(
      (n) => {
        if (page !== 'activity') shell?.setBadge(n);
      },
      () => {
        // The badge stays as it was; the next activity event asks again.
      },
    );
  }

  /** Feeds of the shell: the server state in the footer and the badge, until the shell goes. */
  function startShellFeeds(s: Shell): () => void {
    const setMcp = (o: { mcp_url: string | null; mcp_error: Parameters<Shell['setMcp']>[1] }): void =>
      s.setMcp(o.mcp_url, o.mcp_error);
    api.getIndexStatus().then(setMcp, () => {
      // The footer stays empty; the next index event fills it.
    });
    const offIndex = subscribe(api.onIndex(setMcp));
    const offActivity = subscribe(api.onActivity(refreshBadge));
    refreshBadge();
    return () => {
      offIndex();
      offActivity();
    };
  }

  function dropShell(): void {
    stopShellFeeds?.();
    stopShellFeeds = null;
    shell?.dispose();
    shell = null;
  }

  function markSeen(id: number): void {
    api.markActivitySeen(id).catch(() => {
      // Not saved: the badge comes back at the next start.
    });
  }

  function showPage(next: ShellPage): void {
    if (!shell) return;
    unmountPage();
    page = next;
    shell.setPage(next);
    const body = el('div', next === 'settings' ? 'app-body settings-body' : 'app-body');
    const bar = el('header', 'app-header');
    bar.append(el('h1', undefined, t(TITLES[next])));
    shell.main.replaceChildren(bar, body);
    if (next === 'overview') {
      home = mountHome(body, latest, {
        onChanged: changed,
        onAddAgent: () => navigate('agents'),
        onOpenActivity: () => navigate('activity'),
      });
    } else if (next === 'activity') {
      shell.setBadge(0);
      disposePage = mountActivity(body, markSeen);
    } else if (next === 'agents') {
      disposePage = mountAgents(body);
    } else {
      // Adding or removing an account there refreshes the view like the status cards do.
      settings = mountSettings(body, changed, settingsPage);
    }
  }

  function navigate(next: ShellPage): void {
    if (latest.length > 0 && next !== page) showPage(next);
  }

  function ensureShell(): void {
    if (shell) return;
    shell = mountShell(app, { navigate });
    stopShellFeeds = startShellFeeds(shell);
  }

  function show(accounts: AccountStatus[]): void {
    latest = accounts;
    if (accounts.length === 0) {
      // Drawn whenever it is not shown yet (also over an error paragraph); kept while typing.
      if (page !== 'wizard') {
        unmountPage();
        dropShell();
        page = 'wizard';
        const wrap = el('div', 'wizard-page');
        app.replaceChildren(wrap);
        disposeWizard = mountWizard(wrap, wizardDone);
      }
      return;
    }
    // The wizard adds the account in its third step but goes on with indexing and the agent; the
    // shell appears when it is finished.
    if (page === 'wizard') return;
    if (page === null) {
      ensureShell();
      showPage('overview');
    } else if (page === 'overview') home?.update(accounts);
    else if (page === 'settings') settings?.update(accounts);
  }

  /** The wizard is finished or skipped: the shell with the overview. */
  function wizardDone(): void {
    unmountPage();
    // The account the wizard added may not have reached `latest` yet: then ask the backend.
    if (latest.length > 0) show(latest);
    else changed();
  }

  /** Draws the current page again with the texts of the current language (the wizard does that itself). */
  function rerender(): void {
    if (page !== null && page !== 'wizard') {
      showPage(page);
    }
  }

  // The language is switched from the settings (`setLanguage`); every open view follows it.
  onLanguageChange(rerender);

  return { show, refresh, openSettings: () => navigate('settings'), openHome: () => navigate('overview'), rerender };
}
