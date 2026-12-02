import type { UiMessage } from './api';
import { button, el } from './dom';
import { messageText, t } from './i18n';

/**
 * The Claude Code command: through the installed stdio bridge when its path is known (it survives
 * restarts of the app and starts it), else (dev build) straight over HTTP.
 */
export function claudeCodeCommand(url: string, token: string, stdioPath: string | null = null): string {
  if (stdioPath !== null) return `claude mcp add mailbrain --env MAILBRAIN_TOKEN=${token} -- "${stdioPath}"`;
  return `claude mcp add --transport http mailbrain ${url} --header "Authorization: Bearer ${token}"`;
}

export interface BridgeBox {
  root: HTMLElement;
  /** The latest `get_index_status` values. */
  set(o: { stdio_path: string | null; mcp_url: string | null; mcp_error: UiMessage | null }): void;
}

/**
 * The way to connect an agent: the installed stdio bridge's path with a copy button whenever the
 * backend reports one; without it (dev build) the HTTP command with the server's own address.
 */
export function createBridgeBox(): BridgeBox {
  const root = el('div', 'bridge');
  const label = el('p', 'muted');
  const code = el('code', 'bridge-path');
  const copyButton = button('');
  const status = el('span', 'muted');
  status.setAttribute('role', 'status');
  const row = el('div', 'bridge-row');
  row.append(copyButton, status);
  root.append(label, code, row);
  let text = '';
  let state: Parameters<BridgeBox['set']>[0] | null = null;

  copyButton.addEventListener('click', () => {
    void (async () => {
      try {
        if (!navigator.clipboard) throw new Error('no clipboard');
        await navigator.clipboard.writeText(text);
        status.textContent = t('agents.copied');
      } catch {
        status.textContent = t('agents.copy_failed');
      }
    })();
  });

  function draw(): void {
    status.textContent = '';
    if (!state) {
      root.hidden = true;
      return;
    }
    root.hidden = false;
    if (state.stdio_path !== null) {
      text = state.stdio_path;
      label.textContent = t('bridge.stdio');
      copyButton.textContent = t('bridge.copy_path');
    } else if (state.mcp_url !== null && state.mcp_error === null) {
      text = claudeCodeCommand(state.mcp_url, t('bridge.key_placeholder'));
      label.textContent = t('bridge.http');
      copyButton.textContent = t('agents.copy_command');
    } else {
      text = '';
      label.textContent = state.mcp_error ? messageText(state.mcp_error) : t('shell.mcp_off');
    }
    code.textContent = text;
    code.hidden = text === '';
    row.hidden = text === '';
  }
  draw();

  return {
    root,
    set(o) {
      state = o;
      draw();
    },
  };
}
