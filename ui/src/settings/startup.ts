import { api, errorText, type AutostartStatus } from '../api';
import { el, errorLine, setError } from '../dom';
import { t } from '../i18n';
import { section } from './controls';
import type { SettingsPage } from './app';

/** Start: the start-at-login switch and what closing the window does. */
export function createStartupSettings(): SettingsPage {
  let disposed = false;
  let status: AutostartStatus | null = null;
  const root = el('div', 'settings');
  const err = errorLine();
  const sec = section(t('startup.title'), 'set-startup-title');
  const row = el('label', 'radio');
  const box = el('input');
  box.type = 'checkbox';
  box.id = 'set-autostart';
  box.disabled = true;
  row.append(box, el('span', undefined, t('startup.at_login')));
  const note = el('p', 'muted', t('startup.unavailable'));
  note.id = 'set-autostart-note';
  note.hidden = true;
  const tray = el('p', 'muted', t('startup.tray'));
  sec.append(row, note, tray, err);
  root.append(sec);

  function show(): void {
    if (!status) return;
    box.checked = status.enabled;
    box.disabled = !status.available;
    note.hidden = status.available;
    if (status.available) box.removeAttribute('aria-describedby');
    else box.setAttribute('aria-describedby', note.id);
  }

  function take(next: AutostartStatus): void {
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
    api.setAutostart(box.checked).then(take).catch(fail);
  });

  api.getAutostart().then(take).catch(fail);
  return { root, dispose() { disposed = true; } };
}
