import type { UiMessage } from '../api';
import { de, type Key } from './de';
import { en } from './en';

export type Lang = 'de' | 'en';
type Params = Record<string, string | number>;
type MessageParams = NonNullable<UiMessage['params']>;

let current: Lang = 'de';
const listeners = new Set<() => void>();

export function setLanguage(lang: Lang): void {
  // The document language drives hyphenation, screen-reader voices and spell checking.
  document.documentElement.lang = lang;
  if (lang === current) return;
  current = lang;
  for (const cb of [...listeners]) cb();
}

export function getLanguage(): Lang {
  return current;
}

export function locale(): 'de-DE' | 'en-GB' {
  return current === 'de' ? 'de-DE' : 'en-GB';
}

/** Returns the unsubscribe function. */
export function onLanguageChange(cb: () => void): () => void {
  listeners.add(cb);
  return () => {
    listeners.delete(cb);
  };
}

/**
 * `{name}` inserts a param, `{name:n}` a locale-formatted number and `{name|one|other}` the
 * singular when the param is 1, else the plural (a counted noun).
 * Use the inline form when one text counts a noun (`Sent to {n} {n|recipient|recipients}`);
 * use `plural()` / `_one` + `_other` keys when the counted noun is its own text that other
 * messages nest (`style_mails_one`) or the singular needs a different sentence.
 */
function fill(text: string, params?: Params): string {
  return text.replace(
    /\{(\w+)(?::(n)|\|([^|}]*)\|([^}]*))?\}/g,
    (_m, name: string, num?: string, one?: string, other?: string) => {
      const value = params?.[name];
      if (value === undefined) return '';
      if (one !== undefined) return Number(value) === 1 ? one : (other ?? '');
      if (num) return new Intl.NumberFormat(locale()).format(Number(value));
      return String(value);
    },
  );
}

export function t(key: Key, params?: Params): string {
  const dict: Record<Key, string> = current === 'de' ? de : en;
  return fill(dict[key], params);
}

/** Picks `${base}_one` for n = 1, else `${base}_other`; n is passed as `n`. */
export function plural(base: string, n: number, params?: Params): string {
  return t(`${base}_${n === 1 ? 'one' : 'other'}` as Key, { ...params, n });
}

function hasKey(key: string): boolean {
  return Object.prototype.hasOwnProperty.call(de, key);
}

/** A nested message is rendered where it stands; a folder `role` and an `entity` are translated by name. */
function resolveParams(params: MessageParams | undefined): Params | undefined {
  if (!params) return undefined;
  const out: Params = {};
  for (const [name, value] of Object.entries(params)) {
    if (typeof value === 'object' && value !== null) out[name] = messageText(value);
    else if (name === 'role' && hasKey(`folder_role.${value}`)) out[name] = t(`folder_role.${value}` as Key);
    else if (name === 'entity' && hasKey(`entity.${value}`)) out[name] = t(`entity.${value}` as Key);
    else out[name] = value;
  }
  return out;
}

export function messageText(m: UiMessage): string {
  const key = `msg.${m.code}`;
  return hasKey(key) ? t(key as Key, resolveParams(m.params)) : t('msg.internal');
}
