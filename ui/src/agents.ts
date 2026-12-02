import { api, errorText, type McpClient } from './api';
import { messageText, t } from './i18n';
import { createBridgeBox } from './bridge';
import { button, el, errorLine, formatDateTime, setError } from './dom';

const DEFAULT_URL = 'http://127.0.0.1:47600/mcp';

/**
 * The Claude Code command: through the installed stdio bridge when its path is known (it survives
 * restarts of the app and starts it), else (dev build) straight over HTTP.
 */
export function claudeCodeCommand(url: string, token: string, stdioPath: string | null = null): string {
  if (stdioPath !== null) return `claude mcp add mailbrain --env MAILBRAIN_TOKEN=${token} -- "${stdioPath}"`;
  return `claude mcp add --transport http mailbrain ${url} --header "Authorization: Bearer ${token}"`;
}

export function stdioConfig(token: string, path: string | null = null): string {
  return JSON.stringify(
    {
      mcpServers: {
        mailbrain: { command: path ?? 'mailbrain-mcp-stdio', env: { MAILBRAIN_TOKEN: token } },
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

  const address = el('p');
  const addressError = errorLine();
  // Always shown when the backend reports the bridge, not only after a key was created.
  const bridge = createBridgeBox();
  const clientsRoot = el('ul', 'clients');
  const noClients = el('p', 'muted', t('agents.none'));
  noClients.hidden = true;
  const actionError = errorLine();
  const tokenRoot = el('div');

  const form = el('form', 'add-agent');
  const label = el('label', undefined, t('agents.name_label'));
  const input = el('input');
  input.id = 'agent-name';
  input.autocomplete = 'off';
  label.htmlFor = input.id;
  const add = el('button', 'primary', t('agents.add'));
  add.type = 'submit';
  const field = el('div', 'field');
  field.append(label, input);
  form.append(field, add);

  panel.append(address, addressError, bridge.root, clientsRoot, noClients, actionError, tokenRoot, form);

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
      if (disposed) return;
      clients = list;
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

  function showToken(token: string): void {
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
      row,
      status,
      // The hint describes the bridge command, which is shown only with an installed bridge.
      ...(stdioPath !== null ? [el('p', 'muted', t('agents.stdio_recommended'))] : []),
      snippet('Claude Code', claudeCodeCommand(url, token, stdioPath), t('agents.copy_command'), status),
      snippet(t('agents.other_clients'), stdioConfig(token, stdioPath), t('agents.copy_json'), status),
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
      const created = await api.createMcpClient(name);
      if (disposed) return;
      setError(actionError, null);
      input.value = '';
      showToken(created.token);
      await loadClients();
    } catch (e) {
      if (!disposed) setError(actionError, errorText(e));
    } finally {
      add.disabled = false;
    }
  }

  void loadAddress();
  void loadClients();

  return () => {
    disposed = true;
    clearToken();
    panel.replaceChildren();
  };
}
