import type { AccountStatus } from './api';
import { el } from './dom';
import { t } from './i18n';
import { mountStatus } from './status';

export interface Home {
  /** A fresh status snapshot for the status cards. */
  update(accounts: AccountStatus[]): void;
  dispose(): void;
}

/** The overview page: the status cards (agents and activity have their own pages now). */
export function mountHome(root: HTMLElement, accounts: AccountStatus[], onChanged: () => void): Home {
  const status = el('section', 'home-status');
  status.setAttribute('aria-label', t('home.status'));
  const home = el('div', 'home');
  home.append(status);
  root.append(home);

  const statusPanel = mountStatus(status, accounts, onChanged);
  let disposed = false;

  return {
    update(list) {
      if (!disposed) statusPanel.update(list);
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      statusPanel.dispose();
      home.remove();
    },
  };
}
