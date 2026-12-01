import { api } from './api';
import { setLanguage, t } from './i18n';
import type { View } from './view';

/**
 * Starts the app: the saved language first (the default stays when it cannot be read), then the
 * status. A failing status shows an error line instead of the view.
 */
export async function startApp(app: HTMLElement, view: View): Promise<void> {
  try {
    try {
      setLanguage((await api.getLanguage()).effective);
    } catch {
      // The default language is good enough; the app must still start.
    }
    await api.onStatus(view.show);
    await view.refresh();
  } catch {
    const p = document.createElement('p');
    p.className = 'error';
    p.setAttribute('role', 'alert');
    p.textContent = t('frame.status_failed');
    app.replaceChildren(p);
  }
}
