import { api, errorText, type UpdateStatus } from '../api';
import { button, el, errorLine, formatDateTime, setError } from '../dom';
import { messageText, t } from '../i18n';
import { createInstaller } from '../update-banner';
import { section } from './controls';
import type { SettingsPage } from './app';

/** Updates: the version, the automatic check switch, "check now" and what the last check found. */
export function createUpdateSettings(): SettingsPage {
  let disposed = false;
  let status: UpdateStatus | null = null;
  const root = el('div', 'settings');
  const err = errorLine();
  const sec = section(t('updates.title'), 'set-updates-title');
  const current = el('p');
  const row = el('label', 'radio');
  const box = el('input');
  box.type = 'checkbox';
  box.id = 'set-update-check';
  row.append(box, el('span', undefined, t('updates.auto')));
  const check = button(t('updates.check_now'));
  check.id = 'update-check-now';
  const result = el('p');
  result.setAttribute('role', 'status');
  const actions = el('div');
  const installer = createInstaller(() => show());
  sec.append(current, row, check, result, actions, err);
  root.append(sec);

  function show(): void {
    if (!status) return;
    const s = status;
    current.textContent = t('updates.current', { v: s.current });
    box.checked = s.enabled;
    const lines: string[] = [];
    actions.replaceChildren();
    if (s.error) lines.push(messageText(s.error));
    else if (s.available !== null) lines.push(t('updates.available', { v: s.available }));
    else if (s.last_checked !== null) lines.push(t('updates.up_to_date'));
    if (s.last_checked !== null) lines.push(t('updates.last_checked', { time: formatDateTime(s.last_checked) }));
    result.textContent = lines.join(' ');
    // A version the notice no longer offers (dismissed) can still be installed from here.
    if (!s.error && s.available !== null) {
      actions.append(installer.controls({ ...s, available: s.available }, false));
    }
  }

  function take(next: UpdateStatus): void {
    if (disposed) return;
    status = next;
    show();
  }

  function fail(e: unknown): void {
    if (disposed) return;
    setError(err, errorText(e));
    show();
  }

  box.addEventListener('change', () => {
    setError(err, null);
    api.setUpdateCheck(box.checked).then(take).catch(fail);
  });
  check.addEventListener('click', () => {
    setError(err, null);
    check.disabled = true;
    api.checkForUpdate().then(take).catch(fail).finally(() => { check.disabled = false; });
  });

  api.getUpdateStatus().then(take).catch(fail);
  return { root, dispose() { disposed = true; installer.dispose(); } };
}
