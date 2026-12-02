import { claudeCodeCommand, stdioConfig } from '../agents';
import { api, errorText } from '../api';
import { button, el, errorLine, setError } from '../dom';
import { t } from '../i18n';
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

  function showKey(command: string, json: string): void {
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
      block(t('wizard.agent_command'), command),
      block(t('wizard.agent_json'), json),
      status,
    );
    const copy = button(t('wizard.copy_finish'), 'primary');
    copy.addEventListener('click', () => {
      void copyText(command).then((copied) => {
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
        const [created, overview] = await Promise.all([api.createMcpClient(nameInput.value.trim()), api.getIndexStatus()]);
        if (disposed) return;
        const url = overview.mcp_url ?? '';
        showKey(claudeCodeCommand(url, created.token, overview.stdio_path), stdioConfig(created.token, overview.stdio_path));
        nameField.hidden = true;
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
