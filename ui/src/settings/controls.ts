import { button, el } from '../dom';
import { t } from '../i18n';

/** Small form builders shared by the settings sections. */

export const INSTRUCTIONS_MAX = 20000;

/** A labelled control; the id ties label and control together. */
export function field(labelText: string, control: HTMLElement, id: string): HTMLElement {
  const wrap = el('div', 'field');
  const label = el('label', undefined, labelText);
  label.htmlFor = id;
  control.id = id;
  wrap.append(label, control);
  return wrap;
}

/** The parts of `wa-switch` the settings use (the element itself is registered in wa.ts). */
export type SwitchElement = HTMLElement & { checked: boolean; disabled: boolean };

/** A Web Awesome switch with its label text; it fires `change` when toggled. */
export function switchControl(id: string, labelText: string): SwitchElement {
  const sw = el('wa-switch') as SwitchElement;
  sw.id = id;
  sw.checked = false;
  sw.textContent = labelText;
  return sw;
}

export function textInput(type = 'text', opts: { required?: boolean } = {}): HTMLInputElement {
  const i = el('input');
  i.type = type;
  i.autocomplete = 'off';
  i.required = opts.required ?? false;
  return i;
}

/** The trimmed text as a whole number from `min` to `max`, else `null`. Only digits count: no sign, point or exponent. */
export function parseIntInRange(raw: string, min: number, max: number): number | null {
  const t = raw.trim();
  if (!/^\d+$/.test(t)) return null;
  const n = Number(t);
  return Number.isSafeInteger(n) && n >= min && n <= max ? n : null;
}

export function textArea(rows: number): HTMLTextAreaElement {
  const t = el('textarea');
  t.rows = rows;
  t.spellcheck = false;
  return t;
}

export function submitButton(text: string): HTMLButtonElement {
  const b = button(text, 'primary');
  b.type = 'submit';
  return b;
}

/** A settings card with its heading; `id` is the heading's id the card is labelled by. */
export function section(title: string, id: string): HTMLElement {
  const s = el('section', 'card settings-section');
  s.setAttribute('aria-labelledby', id);
  const h = el('h2', undefined, title);
  h.id = id;
  s.append(h);
  return s;
}

/** `{n} of 20,000 characters`, counted in characters like the backend. */
export function counterText(value: string, max = INSTRUCTIONS_MAX): string {
  const n = [...value].length;
  return t('controls.counter', { n, max });
}

/** A labelled textarea with a live character counter below it. */
export function countedTextArea(
  value: string, id: string, labelText: string, onInput?: (v: string) => void, max = INSTRUCTIONS_MAX,
): HTMLElement {
  const area = textArea(8);
  area.value = value;
  const counter = el('p', 'muted', counterText(value, max));
  area.addEventListener('input', () => {
    counter.textContent = counterText(area.value, max);
    onInput?.(area.value);
  });
  const wrap = field(labelText, area, id);
  wrap.append(counter);
  return wrap;
}
