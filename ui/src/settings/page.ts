import type { AccountStatus } from '../api';
import { button, el } from '../dom';
import { plural, t } from '../i18n';
import { ACCOUNT_PAGES, type AccountPage } from './account';

export type SettingsPageId =
  | 'language' | 'startup' | 'updates' | 'attachments' | 'instructions' | 'llm' | 'accounts' | `account:${number}:${AccountPage['id']}`;

interface Entry { id: SettingsPageId; label: string; navId: string }
interface Group { title: string; entries: Entry[] }


export function accountPageId(accountId: number, page: AccountPage['id']): SettingsPageId {
  return `account:${accountId}:${page}`;
}

/** The account and page an id names, or `null` for the app-wide pages. */
export function parseAccountPage(id: SettingsPageId): { accountId: number; page: AccountPage } | null {
  const m = /^account:(\d+):(\w+)$/.exec(id);
  const page = m && ACCOUNT_PAGES.find((p) => p.id === m[2]);
  return m && page ? { accountId: Number(m[1]), page } : null;
}

/** The account whose pages the menu shows: the one of the open page, else the remembered one, else the first. */
export function currentAccount(
  accounts: AccountStatus[], page: SettingsPageId, remembered: number | null,
): AccountStatus | null {
  const open = parseAccountPage(page)?.accountId;
  return accounts.find((a) => a.account_id === open)
    ?? accounts.find((a) => a.account_id === remembered)
    ?? accounts[0]
    ?? null;
}

function groups(account: AccountStatus | null): Group[] {
  return [
    {
      title: t('settings.group_general'),
      entries: [
        { id: 'language', label: t('lang.label'), navId: 'set-nav-language' },
        { id: 'startup', label: t('startup.title'), navId: 'set-nav-startup' },
        { id: 'updates', label: t('updates.title'), navId: 'set-nav-updates' },
        { id: 'attachments', label: t('settings.nav_attachments'), navId: 'set-nav-attachments' },
        { id: 'instructions', label: t('settings.nav_instructions'), navId: 'set-nav-instructions' },
        { id: 'llm', label: t('settings.nav_llm'), navId: 'set-nav-llm' },
      ],
    },
    {
      title: t('settings.group_accounts'),
      entries: [{ id: 'accounts', label: t('settings.nav_accounts'), navId: 'set-nav-accounts' }],
    },
    ...(account ? [{
      title: account.address,
      entries: ACCOUNT_PAGES.map((p) => ({
        id: accountPageId(account.account_id, p.id), label: p.label(), navId: `set-nav-${account.account_id}-${p.id}`,
      })),
    }] : []),
  ];
}

export interface AccountSwitcher {
  root: HTMLElement;
  /** Shows the accounts with `current` chosen; hidden without an account. */
  update(accounts: AccountStatus[], current: AccountStatus | null): void;
}

/** The highlighted account choice at the top of the settings: the menu below follows it. */
export function createAccountSwitcher(onSwitch: (accountId: number) => void): AccountSwitcher {
  const root = el('div', 'settings-account');
  const label = el('label', undefined, t('settings.switcher_label'));
  const select = el('select');
  select.id = 'set-account-select';
  label.htmlFor = select.id;
  const count = el('span', 'muted settings-account-count');
  root.append(label, select, count);
  root.hidden = true;
  select.addEventListener('change', () => onSwitch(Number(select.value)));
  let key = '';
  return {
    root,
    update(accounts, current) {
      root.hidden = accounts.length === 0;
      const nextKey = JSON.stringify(accounts.map((a) => [a.account_id, a.address]));
      if (nextKey !== key) {
        key = nextKey;
        select.replaceChildren(...accounts.map((a) => {
          const o = el('option', undefined, a.address);
          o.value = String(a.account_id);
          return o;
        }));
        count.textContent = plural('settings.account_count', accounts.length);
      }
      if (current) select.value = String(current.account_id);
    },
  };
}

export interface SettingsMenu {
  /** Wide layout: grouped buttons. */
  nav: HTMLElement;
  /** Narrow layout: the same entries in a select; CSS shows one of the two. */
  select: HTMLSelectElement;
  /** Rebuilds both with the pages of `account`. */
  setAccount(account: AccountStatus | null): void;
  /** Marks the selected entry in both. */
  setSelected(id: SettingsPageId): void;
}

export function createSettingsMenu(onSelect: (id: SettingsPageId) => void): SettingsMenu {
  const nav = el('nav', 'settings-nav');
  nav.setAttribute('aria-label', t('frame.settings'));
  const select = el('select');
  select.id = 'set-nav-select';
  select.setAttribute('aria-label', t('frame.settings'));
  select.addEventListener('change', () => onSelect(select.value as SettingsPageId));
  let selected: SettingsPageId = 'accounts';
  let key = '';

  function mark(): void {
    for (const b of nav.querySelectorAll<HTMLButtonElement>('button[data-page]')) {
      if (b.dataset.page === selected) b.setAttribute('aria-current', 'page');
      else b.removeAttribute('aria-current');
    }
    select.value = selected;
  }

  return {
    nav,
    select,
    setAccount(account) {
      const next = groups(account);
      const nextKey = JSON.stringify(next);
      if (nextKey === key) return;
      key = nextKey;
      nav.replaceChildren(...next.map((g) => {
        const wrap = el('div', 'settings-nav-group');
        const list = el('ul', 'plain-list');
        for (const e of g.entries) {
          const b = button(e.label);
          b.id = e.navId;
          b.dataset.page = e.id;
          b.addEventListener('click', () => onSelect(e.id));
          const li = el('li');
          li.append(b);
          list.append(li);
        }
        wrap.append(el('h3', undefined, g.title), list);
        return wrap;
      }));
      select.replaceChildren(...next.map((g) => {
        const og = el('optgroup');
        og.label = g.title;
        for (const e of g.entries) {
          const o = el('option', undefined, e.label);
          o.value = e.id;
          og.append(o);
        }
        return og;
      }));
      mark();
    },
    setSelected(id) {
      selected = id;
      mark();
    },
  };
}
