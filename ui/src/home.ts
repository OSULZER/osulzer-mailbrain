import { mountActivity } from './activity';
import { mountAgents } from './agents';
import type { AccountStatus } from './api';
import { el } from './dom';
import { t } from './i18n';
import { mountStatus } from './status';

export interface Home {
  /** A fresh status snapshot for the status cards. */
  update(accounts: AccountStatus[]): void;
  dispose(): void;
}

/**
 * The start page: status and agents on the left, the activity log on the right (below each other
 * on narrow windows). Each part keeps its own mount and dispose.
 */
export function mountHome(root: HTMLElement, accounts: AccountStatus[], onChanged: () => void): Home {
  const status = el('section', 'home-status');
  status.setAttribute('aria-label', t('home.status'));
  const agents = el('section', 'home-agents');
  agents.setAttribute('aria-label', t('home.agents'));
  const activity = el('aside', 'home-activity');
  activity.setAttribute('aria-label', t('home.activity'));
  const home = el('div', 'home');
  home.append(status, agents, activity);
  root.append(home);

  const statusPanel = mountStatus(status, accounts, onChanged);
  const disposeAgents = mountAgents(agents);
  const disposeActivity = mountActivity(activity);
  let disposed = false;

  return {
    update(list) {
      if (!disposed) statusPanel.update(list);
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      statusPanel.dispose();
      disposeAgents();
      disposeActivity();
      home.remove();
    },
  };
}
