import type { SmtpSecurity } from './api';
import { t } from './i18n';
import { parseIntInRange } from './settings/controls';

/** Default outgoing server for an IMAP host: `imap.x.at` -> `smtp.x.at`, else the same host. */
export function defaultSmtpHost(imapHost: string): string {
  const h = imapHost.trim();
  return /^imap\./i.test(h) ? `smtp.${h.slice(5)}` : h;
}

/** Client-side checks mirrored by `validate` in src-tauri/src/commands.rs; null if fine. */
export function validateForm(port: string, password: string): string | null {
  if (parseIntInRange(port, 1, 65535) === null) {
    return t('account_form.port_invalid');
  }
  if (password === '') return t('account_form.password_missing');
  return null;
}

export type Provider = 'gmail' | 'imap';

export interface ProviderDefaults {
  imapHost: string;
  imapPort: number;
  imapSecurity: SmtpSecurity;
  smtpHost: string;
  smtpPort: number;
  smtpSecurity: SmtpSecurity;
}

/** Server presets per provider; null means "fill in yourself". */
export function providerDefaults(p: Provider): ProviderDefaults | null {
  if (p === 'gmail') {
    return {
      imapHost: 'imap.gmail.com', imapPort: 993, imapSecurity: 'tls',
      smtpHost: 'smtp.gmail.com', smtpPort: 465, smtpSecurity: 'tls',
    };
  }
  return null;
}

export function looksLikeGmail(address: string): boolean {
  return /@(gmail|googlemail)\.com$/i.test(address.trim());
}
