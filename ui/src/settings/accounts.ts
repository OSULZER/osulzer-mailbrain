import { createAccountForm } from '../account-form';
import { api, errorText, type AccountStatus } from '../api';
import { button, el, errorLine, keepFocus, setError } from '../dom';
import { t } from '../i18n';
import { removeConfirmText, stateLabel } from '../status';
import { section } from './controls';

export interface AccountsSection {
  root: HTMLElement;
  /** Shows these accounts; an open form or confirmation stays as it is. */
  update(accounts: AccountStatus[]): void;
}

/**
 * „Konten verwalten": the accounts with their state, „Entfernen" with an inline confirmation per
 * account, and „Konto hinzufügen", which opens the account form inside the section.
 * `onRemoved` / `onAdded` run after the backend confirmed the change.
 */
export function createAccountsSection(handlers: {
  onRemoved: (accountId: number) => void;
  onAdded: (account: AccountStatus) => void;
}): AccountsSection {
  const root = section(t('settings.nav_accounts'), 'set-accounts-title');
  const list = el('ul', 'plain-list');
  const err = errorLine();
  const footer = el('div', 'account-add');
  root.append(list, err, footer);

  let accounts: AccountStatus[] = [];
  /** The account whose removal waits for its confirmation; `null` when none. */
  let confirmRemove: number | null = null;
  let removeBusy = false;
  /** What the list showed when it was last built; unchanged lists are not rebuilt. */
  let renderedList = '';
  /** The open account form; kept over list updates so typed input survives. */
  let form: HTMLElement | null = null;

  function removeRow(a: AccountStatus): HTMLElement {
    const li = el('li', 'account-row');
    const head = el('div', 'recipient');
    const info = el('span', 'recipient-entry');
    const state = el('span', 'state', stateLabel(a));
    state.dataset.state = a.sync_state;
    info.append(el('strong', undefined, a.address), ' ', state);
    const rm = button(t('status.confirm_remove'));
    rm.id = `set-account-${a.account_id}-remove`;
    rm.setAttribute('aria-label', t('status.remove_aria', { address: a.address }));
    rm.addEventListener('click', () => {
      setError(err, null);
      confirmRemove = a.account_id;
      renderList(true);
    });
    head.append(info, rm);
    li.append(head);
    if (confirmRemove === a.account_id) {
      const box = el('div', 'confirm');
      box.setAttribute('role', 'group');
      box.setAttribute('aria-label', t('status.remove_aria', { address: a.address }));
      const yes = button(t('status.confirm_remove'), 'danger');
      yes.disabled = removeBusy;
      const no = button(t('common.cancel'));
      yes.addEventListener('click', () => { void remove(a.account_id); });
      no.addEventListener('click', () => {
        confirmRemove = null;
        renderList(true);
      });
      const actions = el('div', 'actions');
      actions.append(yes, no);
      box.append(el('p', undefined, removeConfirmText(a.address)), actions);
      li.append(box);
    }
    return li;
  }

  async function remove(accountId: number): Promise<void> {
    if (removeBusy) return;
    removeBusy = true;
    renderList(true);
    try {
      await api.removeAccount(accountId);
      removeBusy = false;
      confirmRemove = null;
      accounts = accounts.filter((a) => a.account_id !== accountId);
      renderList(true);
      handlers.onRemoved(accountId);
      // The confirmed button is gone with its row: the focus goes to „Konto hinzufügen",
      // or to the open account form.
      (footer.querySelector<HTMLElement>('#set-account-add')
        ?? footer.querySelector<HTMLElement>('#account-provider'))?.focus();
    } catch (e) {
      removeBusy = false;
      setError(err, errorText(e));
      renderList(true);
    }
  }

  /** Rebuilds the list when its content changed (or `force`); the focused button keeps the focus. */
  function renderList(force = false): void {
    if (confirmRemove !== null && !accounts.some((a) => a.account_id === confirmRemove)) confirmRemove = null;
    const key = JSON.stringify([accounts.map((a) => [a.account_id, a.address, a.sync_state]), confirmRemove, removeBusy]);
    if (!force && key === renderedList) return;
    renderedList = key;
    const rows = accounts.map(removeRow);
    keepFocus(list, () => { list.replaceChildren(...rows); return list; });
  }

  function renderFooter(): void {
    if (form) {
      footer.replaceChildren(form);
      return;
    }
    const add = button(t('accounts.add'));
    add.id = 'set-account-add';
    add.addEventListener('click', () => {
      form = createAccountForm(
        (account) => {
          form = null;
          renderFooter();
          if (!accounts.some((a) => a.account_id === account.account_id)) {
            accounts = [...accounts, account];
            renderList();
          }
          handlers.onAdded(account);
        },
        {
          onCancel: () => {
            form = null;
            renderFooter();
            document.getElementById('set-account-add')?.focus();
          },
        },
      );
      renderFooter();
      form.querySelector<HTMLElement>('#account-provider')?.focus();
    });
    footer.replaceChildren(add);
  }

  renderFooter();

  return {
    root,
    update(next) {
      accounts = next;
      renderList();
    },
  };
}
