import { api, errorText, type AccountStatus, type SmtpSecurity } from './api';
import { button, el, errorLine, setError } from './dom';
import { t } from './i18n';
import { field, parseIntInRange, submitButton, textInput } from './settings/controls';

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

/**
 * Builds the connect form; `onAdded` runs once the account was added. With `onCancel` the form
 * shows a „Abbrechen" button (used inside the settings, not on the first-start page).
 */
export function createAccountForm(
  onAdded: (account: AccountStatus) => void,
  opts: { onCancel?: () => void } = {},
): HTMLElement {
  const form = el('form', 'card');
  form.noValidate = true;

  const title = el('h2', undefined, t('account_form.connect'));

  const address = textInput('email', { required: true });
  const host = textInput('text', { required: true });
  const port = textInput('number', { required: true });
  port.min = '1';
  port.max = '65535';
  port.value = '993';
  const username = textInput('text', { required: true });
  const password = textInput('password', { required: true });

  const smtpHost = textInput('text', { required: true });
  const smtpPort = textInput('number', { required: true });
  smtpPort.min = '1';
  smtpPort.max = '65535';
  smtpPort.value = '465';
  const smtpSecurity = el('select');
  for (const [value, text] of [['tls', 'SSL/TLS'], ['starttls', 'STARTTLS']] as const) {
    const o = el('option', undefined, text);
    o.value = value;
    smtpSecurity.append(o);
  }
  const smtp = el('details', 'smtp-section');
  const summary = el('summary', undefined, t('account_form.smtp_summary'));
  const smtpHint = el('p', 'muted', t('account_form.smtp_hint'));
  smtp.append(
    summary, smtpHint,
    field(t('account_form.smtp_server'), smtpHost, 'account-smtp-host'),
    field(t('account_form.smtp_port'), smtpPort, 'account-smtp-port'),
    field(t('account_form.encryption'), smtpSecurity, 'account-smtp-security'),
  );
  // The SMTP host follows the IMAP host until the user changes it themselves.
  let smtpEdited = false;
  smtpHost.addEventListener('input', () => { smtpEdited = true; });
  host.addEventListener('input', () => {
    if (!smtpEdited) smtpHost.value = defaultSmtpHost(host.value);
  });

  // The username follows the address until the user changes it themselves.
  let usernameEdited = false;
  username.addEventListener('input', () => { usernameEdited = true; });
  address.addEventListener('input', () => {
    if (!usernameEdited) username.value = address.value;
  });

  const providerSelect = el('select');
  for (const [value, text] of [['gmail', 'Gmail'], ['imap', t('account_form.provider_other')]] as const) {
    const o = el('option', undefined, text);
    o.value = value;
    providerSelect.append(o);
  }
  providerSelect.value = 'imap';
  const gmailHint = el('p', 'muted gmail-hint', t('account_form.gmail_hint'));
  gmailHint.hidden = true;
  const suggestion = el('p', 'muted gmail-suggestion');
  suggestion.hidden = true;
  const suggestionButton = button(t('account_form.use_gmail'));
  suggestion.append(t('account_form.gmail_suggestion'), suggestionButton);

  const refreshProviderUi = (): void => {
    gmailHint.hidden = providerSelect.value !== 'gmail';
    suggestion.hidden = !(providerSelect.value === 'imap' && looksLikeGmail(address.value));
  };
  const applyProvider = (): void => {
    const d = providerDefaults(providerSelect.value as Provider);
    if (d) {
      host.value = d.imapHost;
      port.value = String(d.imapPort);
      smtpHost.value = d.smtpHost;
      smtpPort.value = String(d.smtpPort);
      smtpSecurity.value = d.smtpSecurity;
      smtpEdited = false;
      if (!usernameEdited) username.value = address.value;
    }
    refreshProviderUi();
  };
  providerSelect.addEventListener('change', applyProvider);
  suggestionButton.addEventListener('click', () => {
    providerSelect.value = 'gmail';
    applyProvider();
  });
  address.addEventListener('input', refreshProviderUi);

  const submit = submitButton(t('account_form.connect'));

  const hint = el(
    'p', 'muted',
    t('account_form.keychain_hint'),
  );

  const error = errorLine();

  form.append(
    title,
    field(t('account_form.provider'), providerSelect, 'account-provider'),
    gmailHint,
    field(t('account_form.address'), address, 'account-address'),
    field(t('account_form.imap_server'), host, 'account-host'),
    field(t('account_form.port'), port, 'account-port'),
    field(t('account_form.username'), username, 'account-username'),
    field(t('account_form.password'), password, 'account-password'),
    suggestion, smtp, submit, hint, error,
  );
  if (opts.onCancel) {
    const cancel = button(t('common.cancel'));
    cancel.addEventListener('click', opts.onCancel);
    submit.after(cancel);
  }

  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (submit.disabled) return;
    // Checked before anything is sent and before the password field is cleared.
    const invalid = validateForm(port.value, password.value);
    if (invalid) {
      setError(error, invalid);
      return;
    }
    const withSmtp = smtpHost.value.trim() !== '';
    if (withSmtp && validateForm(smtpPort.value, 'x') !== null) {
      setError(error, t('account_form.smtp_port_invalid'));
      smtp.open = true;
      return;
    }
    const request = {
      address: address.value,
      imap_host: host.value,
      imap_port: Number(port.value),
      username: username.value,
      password: password.value,
      ...(withSmtp
        ? {
          smtp_host: smtpHost.value.trim(),
          smtp_port: Number(smtpPort.value),
          smtp_security: smtpSecurity.value as SmtpSecurity,
        }
        : {}),
    };
    submit.disabled = true;
    submit.textContent = t('account_form.checking');
    api.addAccount(request).then(
      (account) => {
        password.value = '';
        setError(error, null);
        onAdded(account);
      },
      (e: unknown) => {
        setError(error, errorText(e));
      },
    ).finally(() => {
      submit.disabled = false;
      submit.textContent = t('account_form.connect');
    });
  });

  return form;
}
