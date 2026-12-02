// The only place that imports Web Awesome (free edition, MIT, pinned in package.json).
// Everything is bundled: components are imported one by one (no bundle, no autoloader) and icons
// are served from ui/public/icons, because the CSP allows nothing but 'self'.
// Add a component or an icon here when a page needs it.

// Theme tokens only; native.css and the utility classes would restyle plain elements.
import '@awesome.me/webawesome/dist/styles/themes/default.css';

import '@awesome.me/webawesome/dist/components/badge/badge.js';
import '@awesome.me/webawesome/dist/components/button/button.js';
import '@awesome.me/webawesome/dist/components/callout/callout.js';
import '@awesome.me/webawesome/dist/components/card/card.js';
import '@awesome.me/webawesome/dist/components/copy-button/copy-button.js';
import '@awesome.me/webawesome/dist/components/dialog/dialog.js';
import '@awesome.me/webawesome/dist/components/icon/icon.js';
import '@awesome.me/webawesome/dist/components/input/input.js';
import '@awesome.me/webawesome/dist/components/progress-bar/progress-bar.js';
import '@awesome.me/webawesome/dist/components/switch/switch.js';
import '@awesome.me/webawesome/dist/components/tooltip/tooltip.js';
import { registerIconLibrary } from '@awesome.me/webawesome/dist/components/icon/library.js';

/** Icon names available in ui/public/icons (Font Awesome Free, see NOTICE). Add a file there to add an icon. */
export const ICONS = ['check', 'chevron-down', 'circle-xmark', 'copy', 'eye', 'eye-slash', 'gear', 'xmark'] as const;

const library = {
  // "default" is what <wa-icon name="..."> uses (its stock resolver loads from a CDN),
  // "system" is what the components use for their own icons (its stock resolver fetches data: URLs, which the CSP forbids).
  resolver: (name: string) => `/icons/${name}.svg`,
  mutator: (svg: SVGElement) => svg.setAttribute('fill', 'currentColor'),
};
registerIconLibrary('default', library);
registerIconLibrary('system', library);

/** Web Awesome switches to its dark palette with a class, ours with prefers-color-scheme. Keep them in step. */
export function followColorScheme(root: HTMLElement = document.documentElement): void {
  if (typeof window.matchMedia !== 'function') return;
  const query = window.matchMedia('(prefers-color-scheme: dark)');
  const apply = () => root.classList.toggle('wa-dark', query.matches);
  apply();
  query.addEventListener('change', apply);
}
followColorScheme();
