import { api } from './api';
import { el } from './dom';
import { onLanguageChange, t } from './i18n';

/**
 * Warns when a debug build runs with the release identity (it would work on the real data, keyring
 * and port). Shown only then; a failing query shows nothing.
 */
export function mountDevBanner(host: HTMLElement): { dispose(): void } {
  let warn = false;
  let disposed = false;

  function render(): void {
    if (disposed) return;
    if (!warn) {
      host.replaceChildren();
      return;
    }
    const bar = el('wa-callout', 'dev-banner', t('frame.dev_identity_warning'));
    bar.setAttribute('variant', 'warning');
    bar.setAttribute('role', 'alert');
    host.replaceChildren(bar);
  }

  api.getBuildInfo().then((info) => {
    warn = info.dev && info.release_identity;
    render();
  }).catch(() => {
    // No banner without an answer.
  });
  const off = onLanguageChange(render);
  return {
    dispose() {
      disposed = true;
      off();
    },
  };
}
