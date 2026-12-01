import { locale, plural } from './i18n';

/** `120000` → `120.000` (German) / `120,000` (English). */
export function formatNumber(n: number): string {
  return new Intl.NumberFormat(locale()).format(n);
}

/** `1 Mail`, `0 Mails`, `12.500 Mails` (English: `1 mail`, `12,500 mails`). */
export function mailCount(n: number): string {
  return plural('mails', n);
}
