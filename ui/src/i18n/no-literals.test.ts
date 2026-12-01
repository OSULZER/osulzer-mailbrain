import { describe, expect, it } from 'vitest';

/** UI files that still hold German text; the translation tasks remove their entries. */
export const PENDING: string[] = [];

/** Every UI source file as text, keyed by its path below `ui/src`. */
const SOURCES: Record<string, string> = Object.fromEntries(
  Object.entries(import.meta.glob<string>('../**/*.ts', { query: '?raw', import: 'default', eager: true })).map(
    ([k, v]) => [k.startsWith('./') ? `i18n/${k.slice(2)}` : k.slice(3), v],
  ),
);
const GERMAN = /[äöüÄÖÜß]|\b(Bitte|nicht|Fehler|Konto|Konten|speichern|Einstellungen|Mails?|Anhang|Entwurf|Ordner|wählen)\b/;
const LITERAL = /'(?:[^'\\\n]|\\.)*'|"(?:[^"\\\n]|\\.)*"|`(?:[^`\\]|\\.)*`/g;

function germanLiterals(rel: string): string[] {
  // Comments are not shown to the user: drop block comments and whole-line `//` comments.
  const src = SOURCES[rel]
    .replace(/\/\*[^]*?\*\//g, '')
    .replace(/^\s*\/\/.*$/gm, '');
  return (src.match(LITERAL) ?? []).filter((l) => GERMAN.test(l));
}

const SKIP = new Set(['i18n/de.ts', 'i18n/en.ts']);

describe('no German literals in the UI', () => {
  const all = Object.keys(SOURCES)
    .filter((r) => !r.endsWith('.test.ts') && !SKIP.has(r));

  it('every non-pending file is free of German literals', () => {
    const offenders = all
      .filter((r) => !PENDING.includes(r))
      .filter((r) => germanLiterals(r).length > 0);
    expect(offenders).toEqual([]);
  });

  it('PENDING lists only files that exist and still hold German text', () => {
    const stale = PENDING.filter((r) => !all.includes(r) || germanLiterals(r).length === 0);
    expect(stale).toEqual([]);
  });

  it('PENDING is empty: every file is translated', () => {
    expect(PENDING).toEqual([]);
  });
});
