import { api, errorText, type AccountAccess, type AccountStatus, type McpClient } from './api';
import { createLevelSelect } from './access-select';
import { createGrantRows, type GrantRows } from './grant-rows';
import { messageText, t } from './i18n';
import { claudeCodeCommand, createBridgeBox, urlOverride } from './bridge';
import { button, el, errorLine, formatDateTime, setError } from './dom';

const DEFAULT_URL = 'http://127.0.0.1:47600/mcp';

export { claudeCodeCommand };

export function stdioConfig(token: string, path: string | null = null, url: string | null = null): string {
  const override = urlOverride(url);
  return JSON.stringify(
    {
      mcpServers: {
        mailbrain: {
          command: path ?? 'mailbrain-mcp-stdio',
          env: override === null ? { MAILBRAIN_TOKEN: token } : { MAILBRAIN_TOKEN: token, MAILBRAIN_URL: override },
        },
      },
    },
    null,
    2,
  );
}

/**
 * The agents section: MCP address, client list, creation of a new client. The clear token of a new
 * client lives only in the DOM nodes of `tokenRoot` (and the closures that copy it); it is
 * removed when another agent is created or the page is left. Nothing is stored or logged.
 */
export function mountAgents(panel: HTMLElement): () => void {
  let disposed = false;
  let url = DEFAULT_URL;
  let stdioPath: string | null = null;
  let clients: McpClient[] = [];
  let confirming: number | null = null;
  /** The grants of each live agent by client id; filled by `loadClients`. */
  let grants = new Map<number, AccountAccess[] | null>();
  let grantRows: GrantRows | null = null;

  const address = el('p');
  const addressError = errorLine();
  // Always shown when the backend reports the bridge, not only after a key was created.
  const bridge = createBridgeBox();
  const clientsRoot = el('ul', 'clients');
  const noClients = el('p', 'muted', t('agents.none'));
  noClients.hidden = true;
  const actionError = errorLine();
  const tokenRoot = el('div');

  const form = el('form', 'add-agent card');
  const label = el('label', undefined, t('agents.name_label'));
  const input = el('input');
  input.id = 'agent-name';
  input.autocomplete = 'off';
  label.htmlFor = input.id;
  const add = el('button', 'primary', t('agents.add'));
  add.type = 'submit';
  const field = el('div', 'field');
  field.append(label, input);
  const access = el('fieldset', 'access-fieldset');
  access.hidden = true;
  form.append(field, access, add);

  const connect = el('section', 'card');
  connect.append(address, addressError, bridge.root);
  panel.classList.add('page-stack');
  panel.append(connect, clientsRoot, noClients, actionError, tokenRoot, form);

  function grantList(c: McpClient, own: AccountAccess[]): HTMLElement {
    const box = el('div', 'client-grants');
    box.append(el('p', 'muted', t('agents.grants_title')));
    const list = el('div', 'access-list');
    for (const g of own) {
      const row = el('label', 'access-row');
      row.append(el('span', 'access-name', g.address));
      // Level 3 is confirmed in the select before this runs; a failed save puts the old level back.
      const select = createLevelSelect(g.level, async (level) => {
        select.disabled = true;
        try {
          await api.setAccess(c.id, g.account_id, level);
          g.level = level;
          if (!disposed) setError(actionError, null);
          return true;
        } catch (e) {
          if (!disposed) setError(actionError, errorText(e));
          return false;
        } finally {
          select.disabled = false;
        }
      }, g.address);
      row.append(select);
      list.append(row);
    }
    box.append(list);
    return box;
  }

  function renderClient(c: McpClient): HTMLElement {
    const li = el('li', `client${c.revoked_at !== null ? ' revoked' : ''}`);
    const head = el('div', 'client-head');
    head.append(
      el('strong', undefined, c.name),
      el('span', 'state', c.revoked_at !== null ? t('agents.revoked') : t('agents.active')),
    );
    const details = el(
      'p',
      'muted',
      t('agents.created', { date: formatDateTime(c.created_at) }) + ' · ' +
        (c.last_used_at !== null ? t('agents.last_used', { date: formatDateTime(c.last_used_at) }) : t('agents.never_used')),
    );
    li.append(head, details);
    if (c.revoked_at !== null) return li;
    const own = grants.get(c.id);
    if (own === null) li.append(el('p', 'error', t('agents.grants_failed')));
    else if (own && own.length > 0) li.append(grantList(c, own));

    const actions = el('div', 'actions');
    if (confirming === c.id) {
      const ask = el('span', undefined, t('agents.revoke_confirm', { name: c.name }));
      const yes = button(t('agents.revoke_yes'), 'danger');
      const no = button(t('common.cancel'));
      yes.addEventListener('click', () => void revoke(c.id, yes));
      no.addEventListener('click', () => {
        confirming = null;
        renderClients();
      });
      actions.append(ask, yes, no);
    } else {
      const revokeButton = button(t('agents.revoke'), 'danger');
      revokeButton.addEventListener('click', () => {
        confirming = c.id;
        renderClients();
      });
      actions.append(revokeButton);
    }
    li.append(actions);
    return li;
  }

  function renderClients(): void {
    clientsRoot.replaceChildren(...clients.map(renderClient));
    noClients.hidden = clients.length > 0;
  }

  async function loadClients(): Promise<void> {
    try {
      const list = await api.listMcpClients();
      const loaded = new Map<number, AccountAccess[] | null>();
      await Promise.all(
        list.filter((c) => c.revoked_at === null).map(async (c) => {
          // One failing agent only loses its own grants; the list still renders.
          loaded.set(c.id, await api.getClientAccess(c.id).catch(() => null));
        }),
      );
      if (disposed) return;
      clients = list;
      grants = loaded;
      renderClients();
    } catch (e) {
      if (!disposed) setError(actionError, errorText(e));
    }
  }

  async function revoke(id: number, yes: HTMLButtonElement): Promise<void> {
    yes.disabled = true;
    try {
      await api.revokeMcpClient(id);
      if (disposed) return;
      setError(actionError, null);
      confirming = null;
      await loadClients();
    } catch (e) {
      if (disposed) return;
      yes.disabled = false;
      setError(actionError, errorText(e));
    }
  }

  async function loadAddress(): Promise<void> {
    try {
      const overview = await api.getIndexStatus();
      if (disposed) return;
      if (overview.mcp_url) url = overview.mcp_url;
      stdioPath = overview.stdio_path;
      bridge.set(overview);
      if (overview.mcp_error) {
        address.textContent = '';
        setError(addressError, messageText(overview.mcp_error));
      } else {
        address.textContent = t('agents.mcp_address', { url });
        setError(addressError, null);
      }
    } catch (e) {
      if (!disposed) setError(addressError, errorText(e));
    }
  }

  async function loadMailboxes(): Promise<void> {
    let accounts: AccountStatus[];
    try {
      accounts = await api.getStatus();
    } catch (e) {
      if (!disposed) setError(actionError, errorText(e));
      return;
    }
    if (disposed) return;
    grantRows = createGrantRows(accounts);
    access.replaceChildren(el('legend', undefined, t('agents.access_title')), grantRows.root);
    access.hidden = accounts.length === 0;
  }

  function clearToken(): void {
    tokenRoot.replaceChildren();
  }

  function snippet(title: string, text: string, copyLabel: string, copyStatus: HTMLElement): HTMLElement {
    const box = el('div', 'snippet');
    const copyButton = button(copyLabel);
    copyButton.addEventListener('click', () => void copy(text, copyStatus));
    box.append(el('h4', undefined, title), el('pre', undefined, text), copyButton);
    return box;
  }

  async function copy(text: string, status: HTMLElement): Promise<void> {
    try {
      if (!navigator.clipboard) throw new Error('no clipboard');
      await navigator.clipboard.writeText(text);
      status.textContent = t('agents.copied');
    } catch {
      status.textContent = t('agents.copy_failed');
    }
  }

  function showToken(token: string, noMailbox: boolean): void {
    const box = el('section', 'token-panel');
    const status = el('p', 'muted');
    status.setAttribute('role', 'status');
    const row = el('div', 'token-row');
    const tokenText = el('code', 'token', token);
    const copyButton = button(t('agents.copy'));
    copyButton.addEventListener('click', () => void copy(token, status));
    row.append(tokenText, copyButton);
    box.append(
      el('p', 'note', t('agents.token_once')),
      ...(noMailbox ? [el('p', 'note', t('agents.no_mailbox_note'))] : []),
      row,
      status,
      // The hint describes the bridge command, which is shown only with an installed bridge.
      ...(stdioPath !== null ? [el('p', 'muted', t('agents.stdio_recommended'))] : []),
      snippet('Claude Code', claudeCodeCommand(url, token, stdioPath), t('agents.copy_command'), status),
      snippet(t('agents.other_clients'), stdioConfig(token, stdioPath, url), t('agents.copy_json'), status),
    );
    tokenRoot.replaceChildren(box);
  }

  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    void create(input.value);
  });

  async function create(name: string): Promise<void> {
    clearToken();
    add.disabled = true;
    try {
      const chosen = grantRows?.grants() ?? [];
      const created = await api.createMcpClient(name, chosen);
      if (disposed) return;
      setError(actionError, null);
      input.value = '';
      showToken(created.token, chosen.length === 0);
      void loadMailboxes();
      await loadClients();
    } catch (e) {
      if (!disposed) setError(actionError, errorText(e));
    } finally {
      add.disabled = false;
    }
  }

  void loadAddress();
  void loadClients();
  void loadMailboxes();

  return () => {
    disposed = true;
    clearToken();
    panel.replaceChildren();
  };
}
