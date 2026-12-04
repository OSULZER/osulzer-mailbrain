import { claudeCodeCommand, stdioConfig } from '../agents';
import { api, errorText, type AccountStatus, type UiMessage } from '../api';
import { createGrantRows, type GrantRows } from '../grant-rows';
import { button, el, errorLine, setError } from '../dom';
import { messageText, t } from '../i18n';
import { copyText } from './connect';

export interface AgentStep {
  root: HTMLElement;
  /** The buttons of the footer; they change once the key exists. */
  footer: HTMLElement;
  dispose(): void;
}

/**
 * Step 5 (optional): name, key, the ready command with the bridge path and the JSON for other
 * clients. The clear key lives only in the nodes below and in the closure that copies it;
 * `dispose` removes it. `connected` is the mailbox the wizard just added: it starts at 1 Read,
 * every other mailbox at 0.
 */
export function createAgentStep(finish: () => void, connected: AccountStatus | null = null): AgentStep {
  const root = el('div', 'wizard-agent');
  const footer = el('div', 'wizard-foot-actions');
  let disposed = false;

  const nameInput = el('input');
  nameInput.id = 'wizard-agent-name';
  nameInput.autocomplete = 'off';
  nameInput.value = t('wizard.agent_default_name');
  const label = el('label', undefined, t('wizard.agent_name'));
  label.htmlFor = nameInput.id;
  const create = button(t('wizard.agent_create'), 'primary');
  const nameRow = el('div', 'wizard-pw');
  nameRow.append(nameInput, create);
  const nameField = el('div', 'field');
  nameField.append(label, nameRow);

  const access = el('fieldset', 'access-fieldset');
  access.hidden = true;
  let grantRows: GrantRows | null = null;
  const showMailboxes = (accounts: AccountStatus[]): void => {
    // A level the user already chose stays when the rows are rebuilt.
    const before = grantRows;
    grantRows = createGrantRows(
      accounts,
      (id) => before?.level(id) ?? (id === connected?.account_id ? 1 : 0),
    );
    access.replaceChildren(el('legend', undefined, t('agents.access_title')), grantRows.root);
    access.hidden = accounts.length === 0;
  };
  // The new mailbox is offered at once; the others join when the status is in.
  showMailboxes(connected ? [connected] : []);
  api.getStatus().then(
    (all) => {
      if (disposed || result.childElementCount > 0) return;
      showMailboxes(
        connected && !all.some((a) => a.account_id === connected.account_id) ? [connected, ...all] : all,
      );
    },
    () => {
      // Keep what is shown: the new mailbox alone.
    },
  );

  const error = errorLine();
  const result = el('div', 'wizard-agent-result');
  root.append(el('p', 'wizard-sub', t('wizard.agent_text')), nameField, access, error, result);

  const later = button(t('wizard.later'));
  later.addEventListener('click', finish);
  footer.append(later);

  function showKey(blocks: Array<[string, string]>, copyValue: string, note: string | null, noMailbox: boolean): void {
    const status = el('p', 'error');
    status.setAttribute('role', 'alert');
    status.hidden = true;
    const block = (title: string, text: string): HTMLElement => {
      const box = el('div', 'wizard-snippet');
      box.append(el('h3', undefined, title), el('pre', 'wizard-code', text));
      return box;
    };
    result.replaceChildren(
      el('p', 'wizard-hint', t('agents.token_once')),
      ...(noMailbox ? [el('p', 'wizard-hint', t('agents.no_mailbox_note'))] : []),
      ...(note === null ? [] : [el('p', 'error', note)]),
      ...blocks.map(([title, text]) => block(title, text)),
      status,
    );
    const copy = button(t('wizard.copy_finish'), 'primary');
    copy.addEventListener('click', () => {
      void copyText(copyValue).then((copied) => {
        if (disposed) return;
        if (copied) finish();
        else {
          status.textContent = t('wizard.copy_failed');
          status.hidden = false;
        }
      });
    });
    footer.replaceChildren(later, copy);
  }

  create.addEventListener('click', () => {
    void (async () => {
      create.disabled = true;
      setError(error, null);
      try {
        const chosen = grantRows?.grants() ?? [];
        const created = await api.createMcpClient(nameInput.value.trim(), chosen);
        // The client exists now; whatever happens next, its key must reach the screen.
        let overview: { stdio_path: string | null; mcp_url: string | null; mcp_error: UiMessage | null } = {
          stdio_path: null,
          mcp_url: null,
          mcp_error: null,
        };
        try {
          overview = await api.getIndexStatus();
        } catch {
          // Fall back to "no bridge, no server": the key is shown without a command.
        }
        if (disposed) return;
        nameField.hidden = true;
        access.hidden = true;
        if (overview.stdio_path === null && overview.mcp_url === null) {
          const why = overview.mcp_error ? messageText(overview.mcp_error) : t('shell.mcp_off');
          showKey([[t('wizard.agent_key'), created.token]], created.token, why, chosen.length === 0);
        } else {
          showKey(
            [
              [t('wizard.agent_command'), claudeCodeCommand(overview.mcp_url, created.token, overview.stdio_path)],
              [t('wizard.agent_json'), stdioConfig(created.token, overview.stdio_path, overview.mcp_url)],
            ],
            claudeCodeCommand(overview.mcp_url, created.token, overview.stdio_path),
            null,
            chosen.length === 0,
          );
        }
      } catch (e) {
        if (!disposed) setError(error, errorText(e));
        create.disabled = false;
      }
    })();
  });

  return {
    root,
    footer,
    dispose() {
      disposed = true;
      result.replaceChildren();
      root.replaceChildren();
    },
  };
}
