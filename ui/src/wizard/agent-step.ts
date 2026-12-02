import { claudeCodeCommand, stdioConfig } from '../agents';
import { api, errorText, type UiMessage } from '../api';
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
 * `dispose` removes it.
 */
export function createAgentStep(finish: () => void): AgentStep {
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

  const error = errorLine();
  const result = el('div', 'wizard-agent-result');
  root.append(el('p', 'wizard-sub', t('wizard.agent_text')), nameField, error, result);

  const later = button(t('wizard.later'));
  later.addEventListener('click', finish);
  footer.append(later);

  function showKey(blocks: Array<[string, string]>, copyValue: string, note: string | null): void {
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
        const created = await api.createMcpClient(nameInput.value.trim());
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
        if (overview.stdio_path === null && overview.mcp_url === null) {
          const why = overview.mcp_error ? messageText(overview.mcp_error) : t('shell.mcp_off');
          showKey([[t('wizard.agent_key'), created.token]], created.token, why);
        } else {
          showKey(
            [
              [t('wizard.agent_command'), claudeCodeCommand(overview.mcp_url, created.token, overview.stdio_path)],
              [t('wizard.agent_json'), stdioConfig(created.token, overview.stdio_path, overview.mcp_url)],
            ],
            claudeCodeCommand(overview.mcp_url, created.token, overview.stdio_path),
            null,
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
