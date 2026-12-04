import type { AccessGrant, AccessLevel } from './api';
import { createLevelSelect } from './access-select';
import { el } from './dom';

export interface GrantRows {
  root: HTMLElement;
  /** The rows with a level of 1 or more, as `createMcpClient` wants them. */
  grants(): AccessGrant[];
  /** The level chosen for a mailbox; `undefined` when it has no row. */
  level(accountId: number): AccessLevel | undefined;
}

/**
 * One row per mailbox with the level select, for choosing what a new agent may see. `initial`
 * gives the starting level of a mailbox (0 for no access). Nothing is saved here: the form reads
 * `grants()` when it creates the agent. Choosing level 3 asks for a confirmation first, as
 * everywhere else; until then the row keeps its level.
 */
export function createGrantRows(
  accounts: Array<{ account_id: number; address: string }>,
  initial: (accountId: number) => AccessLevel = () => 0,
): GrantRows {
  const root = el('div', 'access-list');
  const selects = new Map<number, HTMLSelectElement>();
  for (const a of accounts) {
    const row = el('label', 'access-row');
    row.append(el('span', 'access-name', a.address));
    const select = createLevelSelect(initial(a.account_id), () => {}, a.address);
    selects.set(a.account_id, select);
    row.append(select);
    root.append(row);
  }
  return {
    root,
    grants: () =>
      [...selects]
        .map(([accountId, select]) => ({ accountId, level: Number(select.value) as AccessLevel }))
        .filter((g) => g.level >= 1),
    level: (accountId) => {
      const select = selects.get(accountId);
      return select === undefined ? undefined : (Number(select.value) as AccessLevel);
    },
  };
}
