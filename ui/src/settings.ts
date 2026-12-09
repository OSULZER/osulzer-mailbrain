import { api, errorText, type AccountStatus } from './api';
import { el, errorLine, setError } from './dom';
import { mountAccountSettings } from './settings/account';
import { createAccountsSection } from './settings/accounts';
import { createAttachmentSettings, createInstructionsSettings, type SettingsPage } from './settings/app';
import { createLanguageSettings } from './settings/language';
import { createLlmSettings } from './settings/llm';
import { createStartupSettings } from './settings/startup';
import { createUpdateSettings } from './settings/updates';
import { mountSpamSettings } from './settings/account-spam';
import { mountStyleSettings } from './settings/style';
import {
  accountPageId, createAccountSwitcher, createSettingsMenu, currentAccount, parseAccountPage, type SettingsPageId,
} from './settings/page';

export type { SettingsPageId } from './settings/page';

type AppPageId = 'language' | 'startup' | 'updates' | 'attachments' | 'instructions' | 'llm';
const isAppPage = (id: SettingsPageId): id is AppPageId =>
  id === 'language' || id === 'startup' || id === 'updates' || id === 'attachments' || id === 'instructions' || id === 'llm';

/** The page chosen in the settings; kept while the app runs, so it survives leaving and reopening the settings page. */
let selectedPage: SettingsPageId = 'accounts';
/** The account chosen at the top; the menu shows its pages. */
let selectedAccount: number | null = null;

/** Forgets the chosen page and account (tests start at the account management page). */
export function resetSettingsSelection(): void {
  selectedPage = 'accounts';
  selectedAccount = null;
}

export interface SettingsPanel {
  dispose(): void;
  /** The page open now; a remount (language switch) passes it back as `initialPage`. */
  currentPage(): SettingsPageId;
  /** A fresh status snapshot: account list, states and selection follow it. */
  update(accounts: AccountStatus[]): void;
}

/**
 * The settings page: a grouped menu (Allgemein, Konten, one group per account) and the
 * chosen page. `onChanged` runs after an account was added or removed here.
 */
export function mountSettings(
  panel: HTMLElement, onChanged: () => void = () => {}, initialPage?: SettingsPageId,
): SettingsPanel {
  if (initialPage) selectedPage = initialPage;
  let disposed = false;
  /** `null` until the first account list arrived. */
  let accounts: AccountStatus[] | null = null;

  const loadError = errorLine();
  /** The app-wide pages created so far; each loads when first opened and keeps its drafts afterwards. */
  const appPages = new Map<AppPageId, SettingsPage>();
  const accountsSection = createAccountsSection({ onRemoved: removed, onAdded: added });
  const manageRoot = el('div', 'settings');
  manageRoot.append(accountsSection.root);
  const menu = createSettingsMenu(select);
  const switcher = createAccountSwitcher(switchAccount);
  const content = el('div', 'settings-content');
  const layout = el('div', 'settings-page');
  layout.append(menu.nav, content);
  panel.append(loadError, switcher.root, menu.select, layout);
  menu.setAccount(null);

  /** What the content area shows now, with the dispose function of an account page mount. */
  let shown: { key: string; dispose: () => void } | null = null;
  let title: HTMLElement | null = null;

  function select(id: SettingsPageId): void {
    selectedPage = id;
    if (accounts) apply(accounts);
    else render();
  }

  /** Another account at the top: its pages in the menu, and the same page of it is opened. */
  function switchAccount(accountId: number): void {
    selectedAccount = accountId;
    const open = parseAccountPage(selectedPage);
    selectedPage = accountPageId(accountId, open ? open.page.id : 'connection');
    if (accounts) apply(accounts);
  }

  /** The accounts the language model page asks about the spam filter: the listed ones, else a fresh list. */
  async function llmAccountIds(): Promise<number[]> {
    return (accounts ?? await api.getStatus()).map((a) => a.account_id);
  }

  /** The root of an app-wide page, created on first use. */
  function appPage(id: AppPageId): HTMLElement {
    let page = appPages.get(id);
    if (!page) {
      page = id === 'language' ? createLanguageSettings()
        : id === 'startup' ? createStartupSettings()
        : id === 'updates' ? createUpdateSettings()
        : id === 'attachments' ? createAttachmentSettings()
        : id === 'instructions' ? createInstructionsSettings()
        : createLlmSettings(llmAccountIds);
      appPages.set(id, page);
    }
    return page.root;
  }

  function unmountPage(): void {
    shown?.dispose();
    shown = null;
    title = null;
    content.replaceChildren();
  }

  /**
   * Shows the chosen page. A page of an account gets a fresh mount only when the page or the
   * account changes; the old mount is disposed first, so its drafts, confirmations and late
   * answers are dropped and nothing of it is shown in or saved into the new page.
   */
  function render(): void {
    menu.setSelected(selectedPage);
    const target = parseAccountPage(selectedPage);
    if (target && !accounts) {
      unmountPage();
      return;
    }
    const account = target && accounts?.find((a) => a.account_id === target.accountId);
    if (target && account) {
      const text = `${target.page.label()} – ${account.address}`;
      if (shown?.key === selectedPage && title) {
        title.textContent = text;
        return;
      }
      unmountPage();
      title = el('h2', 'settings-page-title', text);
      title.id = 'set-page-title';
      const host = el('div', 'settings');
      content.append(title, host);
      const acc = { id: account.account_id, address: account.address };
      const dispose = target.page.id === 'style'
        ? mountStyleSettings(host, acc, () => select('llm'))
        : target.page.id === 'spam'
          ? mountSpamSettings(host, acc, () => select('llm'), () => select(accountPageId(acc.id, 'folders')))
          : mountAccountSettings(host, acc, target.page.sections);
      shown = { key: selectedPage, dispose };
      return;
    }
    if (shown?.key === selectedPage) return;
    unmountPage();
    const page = isAppPage(selectedPage)
      ? appPage(selectedPage) : manageRoot;
    content.append(page);
    shown = { key: selectedPage, dispose: () => {} };
  }

  /** Takes the account list; a page of an account that is gone falls back to the account management page. */
  function apply(list: AccountStatus[]): void {
    setError(loadError, null);
    accounts = list;
    accountsSection.update(list);
    const target = parseAccountPage(selectedPage);
    if (target && !list.some((a) => a.account_id === target.accountId)) selectedPage = 'accounts';
    const account = currentAccount(list, selectedPage, selectedAccount);
    selectedAccount = account?.account_id ?? null;
    switcher.update(list, account);
    menu.setAccount(account);
    render();
  }

  function removed(accountId: number): void {
    if (!disposed && accounts) apply(accounts.filter((a) => a.account_id !== accountId));
    onChanged();
  }

  function added(account: AccountStatus): void {
    // Also when the settings page was left meanwhile: the next mount shows the new account.
    selectedPage = accountPageId(account.account_id, 'connection');
    if (!disposed) {
      const list = accounts ?? [];
      apply(list.some((a) => a.account_id === account.account_id) ? list : [...list, account]);
    }
    onChanged();
  }

  async function load(): Promise<void> {
    try {
      const list = await api.getStatus();
      // A snapshot pushed by `update` meanwhile is at least as fresh.
      if (disposed || accounts !== null) return;
      apply(list);
    } catch (e) {
      if (!disposed && accounts === null) setError(loadError, errorText(e));
    }
  }
  render();
  void load();

  return {
    currentPage: () => selectedPage,
    dispose() {
      disposed = true;
      for (const page of appPages.values()) page.dispose();
      unmountPage();
      panel.replaceChildren();
    },
    update(list) {
      if (!disposed) apply(list);
    },
  };
}
