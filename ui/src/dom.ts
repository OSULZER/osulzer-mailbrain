/** Small DOM helpers shared by the views. Text only ever goes in through `textContent`. */

import { locale } from './i18n';

export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K, className?: string, text?: string,
): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  if (className) e.className = className;
  if (text !== undefined) e.textContent = text;
  return e;
}

export function button(text: string, className?: string): HTMLButtonElement {
  const b = el('button', className, text);
  b.type = 'button';
  return b;
}

/** An error line: shown with the text, hidden without. */
export function errorLine(): HTMLElement {
  const e = el('p', 'error');
  e.setAttribute('role', 'alert');
  e.hidden = true;
  return e;
}

export function setError(target: HTMLElement, text: string | null): void {
  target.textContent = text ?? '';
  target.hidden = !text;
}

/**
 * Runs `swap`, which rebuilds `scope` or its content and returns the element the content now
 * lives in. If the focus was inside `scope` on an element with an id, the element with that id
 * inside the returned element gets the focus back; a textarea also gets back its selection
 * and scroll position.
 */
export function keepFocus(scope: HTMLElement, swap: () => HTMLElement): void {
  const active = document.activeElement;
  const activeId = active instanceof HTMLElement && scope.contains(active) ? active.id : '';
  // Only a textarea: `setSelectionRange` throws on inputs like `type="number"`.
  const caret = active instanceof HTMLTextAreaElement && activeId
    ? { start: active.selectionStart, end: active.selectionEnd, scroll: active.scrollTop }
    : null;
  const host = swap();
  if (!activeId) return;
  const target = host.querySelector<HTMLElement>(`#${activeId}`);
  target?.focus();
  if (caret && target instanceof HTMLTextAreaElement) {
    target.setSelectionRange(caret.start, caret.end);
    target.scrollTop = caret.scroll;
  }
}

/** Unix seconds as `20.11.2026, 14:05`. `timeZone` is for tests; the app uses the local one. */
export function formatDateTime(unixSeconds: number, timeZone?: string): string {
  return new Intl.DateTimeFormat(locale(), { dateStyle: 'short', timeStyle: 'short', timeZone })
    .format(new Date(unixSeconds * 1000));
}

/**
 * Turns the promise of an event unlisten function into a synchronous one. If the view is gone
 * before the listener is registered, it is removed right when it arrives.
 */
export function subscribe(registration: Promise<() => void>): () => void {
  let off: (() => void) | null = null;
  let stopped = false;
  Promise.resolve(registration)
    .then((fn) => {
      if (stopped) fn();
      else off = fn;
    })
    .catch(() => {
      // Without the event the view still works; it loads when its page is opened.
    });
  return () => {
    stopped = true;
    off?.();
    off = null;
  };
}
