import { expect, test } from 'vitest';

const css = Object.values(
  import.meta.glob<string>('./style.css', { query: '?raw', import: 'default', eager: true }),
)[0];

function block(source: string, start: number): string {
  const open = source.indexOf('{', start);
  let depth = 0;
  for (let i = open; i < source.length; i++) {
    if (source[i] === '{') depth++;
    if (source[i] === '}' && --depth === 0) return source.slice(open + 1, i);
  }
  throw new Error('unbalanced css');
}

function vars(body: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const m of body.matchAll(/(--[\w-]+)\s*:\s*([^;]+);/g)) out[m[1]] = m[2].trim();
  return out;
}

const light = vars(block(css, css.indexOf(':root')));
const dark = vars(block(css, css.indexOf('@media (prefers-color-scheme: dark)')));

function luminance(hex: string): number {
  const n = parseInt(hex.slice(1), 16);
  const [r, g, b] = [(n >> 16) & 255, (n >> 8) & 255, n & 255].map((v) => {
    const c = v / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

test('brand colors', () => {
  expect(light['--primary']).toBe('#d6267a');
  expect(light['--primary-text']).toBe('#ffffff');
  expect(dark['--primary']).toBe('#d6267a');
  expect(dark['--primary-text']).toBe('#ffffff');
  expect(light['--accent']).toBe('#2664b4');
});

test('primary buttons use the primary pair', () => {
  const rule = css.match(/button\.primary\s*\{([^}]*)\}/)![1];
  expect(rule).toContain('var(--primary)');
  expect(rule).toContain('var(--primary-text)');
  expect(rule).not.toContain('var(--accent');
});

test('contrast is at least 4.5:1', () => {
  for (const t of [light, dark]) {
    expect(contrast(t['--primary-text'], t['--primary'])).toBeGreaterThanOrEqual(4.5);
    expect(contrast(t['--accent-text'], t['--accent'])).toBeGreaterThanOrEqual(4.5);
  }
  expect(contrast(light['--accent'], '#f6f7f9')).toBeGreaterThanOrEqual(4.5);
  for (const bg of ['#14171c', '#1d2229']) {
    expect(contrast(dark['--accent'], bg)).toBeGreaterThanOrEqual(4.5);
  }
});
