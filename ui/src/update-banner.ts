import { api, errorText, type UpdateStatus } from './api';
import { button, el, errorLine, setError, subscribe } from './dom';
import { onLanguageChange, t } from './i18n';

/** A version is announced to the user only when it is there and not dismissed. */
export function isNoticeShown(s: UpdateStatus): s is UpdateStatus & { available: string } {
  return s.available !== null && !s.dismissed;
}

export interface Installer {
  /** The install or download-page button of `s` (nothing when there is no update), with the error line. */
  controls(s: UpdateStatus & { available: string }, withIds: boolean): HTMLElement;
}

/**
 * The install flow shared by the notice and the settings page: the button is locked while the
 * install runs, a failure is shown and unlocks it. `redraw` is called when the state changed.
 */
export function createInstaller(redraw: () => void): Installer & { dispose(): void } {
  let installing = false;
  let failure: string | null = null;
  let disposed = false;

  function install(): void {
    installing = true;
    failure = null;
    redraw();
    api.installUpdate().then(() => {
      // The app restarts; if it does not, the button stays locked until it does.
    }).catch((e: unknown) => {
      if (disposed) return;
      installing = false;
      failure = errorText(e);
      redraw();
    });
  }

  function openPage(err: HTMLElement): void {
    setError(err, null);
    api.openReleasePage().catch((e: unknown) => {
      if (!disposed) setError(err, errorText(e));
    });
  }

  return {
    controls(s, withIds) {
      const wrap = el('span', 'update-controls');
      const err = errorLine();
      if (s.install_kind === 'self_update') {
        const b = button(installing ? t('updates.installing') : t('updates.install'), 'primary');
        if (withIds) b.id = 'update-install';
        b.disabled = installing;
        b.addEventListener('click', install);
        wrap.append(b);
      } else {
        const b = button(t('updates.download_page'), 'primary');
        if (withIds) b.id = 'update-download-page';
        b.addEventListener('click', () => openPage(err));
        wrap.append(b);
      }
      setError(err, failure);
      wrap.append(err);
      return wrap;
    },
    dispose() { disposed = true; },
  };
}

/**
 * The notice at the top of the window: "Version X available" with install (or the download
 * page) and "later". It follows `update-available` events and language switches.
 */
export function mountUpdateBanner(host: HTMLElement): { dispose(): void } {
  let status: UpdateStatus | null = null;
  let disposed = false;
  const installer = createInstaller(render);

  function render(): void {
    if (disposed) return;
    if (!status || !isNoticeShown(status)) {
      host.replaceChildren();
      return;
    }
    const s = status;
    const bar = el('wa-callout', 'update-banner');
    bar.setAttribute('variant', 'brand');
    bar.setAttribute('role', 'status');
    bar.setAttribute('aria-label', t('updates.notice_label'));
    const text = el('span', 'update-text', t('updates.available', { v: s.available }));
    const later = button(t('updates.later'));
    later.id = 'update-dismiss';
    later.addEventListener('click', () => {
      api.dismissUpdate(s.available).then((next) => {
        status = next;
        render();
      }).catch(() => {
        // Not saved: the notice stays and can be dismissed again.
      });
    });
    const row = el('div', 'update-row');
    row.append(text, installer.controls(s, true), later);
    bar.append(row);
    host.replaceChildren(bar);
  }

  function take(next: UpdateStatus): void {
    status = next;
    render();
  }

  api.getUpdateStatus().then((s) => {
    // A pushed status may already have arrived; it is at least as new.
    if (!disposed && status === null) take(s);
  }).catch(() => {
    // Without the status there is no notice; the settings page shows the error.
  });
  const unlisten = subscribe(api.onUpdateAvailable(take));
  const offLanguage = onLanguageChange(render);

  return {
    dispose() {
      disposed = true;
      installer.dispose();
      unlisten();
      offLanguage();
      host.replaceChildren();
    },
  };
}
