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

test('sidebar text pairs have at least 4.5:1', () => {
  const surface = { light: '#ffffff', dark: '#1d2229' };
  for (const [name, t] of [['light', light], ['dark', dark]] as const) {
    const merged = { ...light, ...t };
    const bg = name === 'light' ? surface.light : surface.dark;
    expect(contrast(merged['--text'], bg)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(merged['--muted'], bg)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(merged['--nav-on-text'], merged['--nav-on-bg'])).toBeGreaterThanOrEqual(4.5);
    expect(contrast(merged['--text'], merged['--bg'])).toBeGreaterThanOrEqual(4.5);
  }
});

test('Web Awesome brand ramp is built on the primary color', () => {
  expect(light['--wa-color-brand-50']).toBe('#d6267a');
  expect(light['--wa-color-brand-50']).toBe(light['--primary']);
  expect(dark['--wa-color-brand-50'] ?? light['--wa-color-brand-50']).toBe(dark['--primary']);
});

test('Web Awesome maps its surface and text tokens to ours', () => {
  expect(light['--wa-color-surface-default']).toBe('var(--surface)');
  expect(light['--wa-color-text-normal']).toBe('var(--text)');
  expect(light['--wa-color-surface-border']).toBe('var(--border)');
  expect(light['--wa-font-family-body']).toBe('var(--font-body)');
  expect(light['--font-body']).toMatch(/^Inter, "Segoe UI", system-ui/);
  expect(light['--font-body']).not.toMatch(/url\(|https?:/);
});

test('Web Awesome brand pairs keep 4.5:1 in light and dark', () => {
  const b = (n: string) => light[`--wa-color-brand-${n}`];
  // light: quiet/normal fills with their text colors, link on the surface, loud fill with white
  expect(contrast(b('40'), b('95'))).toBeGreaterThanOrEqual(4.5);
  expect(contrast(b('30'), b('90'))).toBeGreaterThanOrEqual(4.5);
  expect(contrast(b('40'), '#ffffff')).toBeGreaterThanOrEqual(4.5);
  expect(contrast('#ffffff', b('50'))).toBeGreaterThanOrEqual(4.5);
  // dark: the same roles use the other end of the ramp
  expect(contrast(b('60'), b('10'))).toBeGreaterThanOrEqual(4.5);
  expect(contrast(b('70'), b('20'))).toBeGreaterThanOrEqual(4.5);
  for (const bg of ['#14171c', '#1d2229']) {
    expect(contrast(b('60'), bg)).toBeGreaterThanOrEqual(4.5);
  }
});

test('the wizard callouts and the chosen tile keep 4.5:1 in light and dark', () => {
  for (const tokens of [light, { ...light, ...dark }]) {
    for (const kind of ['ok', 'warn', 'err']) {
      expect(contrast(tokens[`--${kind}-text`], tokens[`--${kind}-bg`]), kind).toBeGreaterThanOrEqual(4.5);
    }
    expect(contrast(tokens['--nav-on-text'], tokens['--nav-on-bg'])).toBeGreaterThanOrEqual(4.5);
    expect(contrast(tokens['--muted'], tokens['--surface'])).toBeGreaterThanOrEqual(4.5);
    expect(contrast(tokens['--accent'], tokens['--surface'])).toBeGreaterThanOrEqual(4.5);
  }
});

test('selected filters and settings pages use the sidebar pair, which keeps 4.5:1', () => {
  for (const selector of ['.filter-button[aria-pressed="true"]', '.settings-nav button[aria-current="page"]']) {
    const rule = block(css, css.indexOf(`${selector} {`));
    expect(rule, selector).toContain('background: var(--nav-on-bg)');
    expect(rule, selector).toContain('color: var(--nav-on-text)');
  }
});
