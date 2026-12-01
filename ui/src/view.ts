import { createAccountForm } from './account-form';
import { type AccountStatus, api } from './api';
import { button, el } from './dom';
import { mountHome, type Home } from './home';
import { onLanguageChange, t } from './i18n';
import { mountSettings, type SettingsPageId, type SettingsPanel } from './settings';

export interface View {
  /** Shows the connect form without accounts, else the current page (start page or settings). */
  show(accounts: AccountStatus[]): void;
  /** Loads the current status from the backend and shows it. */
  refresh(): Promise<void>;
  /** Switches to the settings page (needs at least one account). */
  openSettings(): void;
  /** Switches back to the start page. */
  openHome(): void;
  /** Draws the current page again (after a language switch); the open settings page and account stay. */
  rerender(): void;
}

type Page = 'connect' | 'home' | 'settings';

/** Switches `app` between the connect form, the start page and the settings page. */
export function createView(app: HTMLElement): View {
  let page: Page | null = null;
  let home: Home | null = null;
  let settings: SettingsPanel | null = null;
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

  /** Runs the dispose of whatever is mounted (the status poll stops with the start page). */
  function unmount(): void {
    home?.dispose();
    settings?.dispose();
    home = null;
    settings = null;
    page = null;
  }

  function header(title: string, action?: HTMLButtonElement): HTMLElement {
    const bar = el('header', 'app-header');
    bar.append(el('h1', undefined, title));
    if (action) bar.append(action);
    return bar;
  }

  function showPage(next: Page, settingsPage?: SettingsPageId): void {
    unmount();
    page = next;
    const body = el('div', next === 'home' ? 'app-body' : 'app-body settings-body');
    if (next === 'home') {
      const open = button('', 'header-button');
      open.id = 'open-settings';
      const icon = el('span', undefined, '⚙');
      icon.setAttribute('aria-hidden', 'true');
      open.append(icon, t('frame.settings'));
      open.addEventListener('click', openSettings);
      app.replaceChildren(header('OSULZER Mailbrain', open), body);
      home = mountHome(body, latest, changed);
    } else {
      const back = button(t('frame.back'), 'header-button');
      back.id = 'close-settings';
      back.addEventListener('click', openHome);
      app.replaceChildren(header(t('frame.settings_title'), back), body);
      // Adding or removing an account there refreshes the view like the status cards do.
      settings = mountSettings(body, changed, settingsPage);
    }
  }

  function openSettings(): void {
    if (latest.length > 0 && page !== 'settings') showPage('settings');
  }

  function openHome(): void {
    if (latest.length > 0 && page !== 'home') showPage('home');
  }

  function show(accounts: AccountStatus[]): void {
    latest = accounts;
    if (accounts.length === 0) {
      // Drawn whenever it is not shown yet (also over an error paragraph); kept while typing.
      if (page !== 'connect') {
        unmount();
        page = 'connect';
        const wrap = el('div', 'connect-page');
        wrap.append(header('OSULZER Mailbrain'), createAccountForm(() => changed()));
        app.replaceChildren(wrap);
      }
      return;
    }
    // With at least one account the connect form is only offered inside the settings.
    if (page === null || page === 'connect') showPage('home');
    else if (page === 'home') home?.update(accounts);
    else settings?.update(accounts);
  }

  /** Draws the connect form or the current page again with the texts of the current language. */
  function rerender(): void {
    if (page === 'home') showPage('home');
    else if (page === 'settings') showPage('settings', settings?.currentPage());
    else if (page === 'connect') {
      page = null;
      show(latest);
    }
  }

  // The language is switched from the settings (`setLanguage`); every open view follows it.
  onLanguageChange(rerender);

  return { show, refresh, openSettings, openHome, rerender };
}
