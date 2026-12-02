import { defaultSmtpHost, providerDefaults, validateForm, type Provider } from '../account-form';
import { api, errorText, type AccountCheck, type AccountStatus, type AddAccountInput, type SmtpSecurity } from '../api';
import { button, el } from '../dom';
import { mailCount } from '../format';
import { t } from '../i18n';
import { field, textInput } from '../settings/controls';

/** Google's help page for creating an app password. */
export const APP_PASSWORD_URL = 'https://support.google.com/accounts/answer/185833';

/** Same rule as `is_gmail_host` in the sync code: only the Gmail IMAP host itself. */
function isGmailHost(host: string): boolean {
  return host.trim().toLowerCase() === 'imap.gmail.com';
}

/**
 * The app has no opener plugin, and following the link inside the webview would replace the app:
 * so a click copies the address and shows it to open in the browser.
 */
async function copyText(text: string): Promise<boolean> {
  try {
    if (!navigator.clipboard) return false;
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

export { copyText };

/** Step 2: the provider tiles (Gmail, Other); Outlook is not offered. */
function providerView(selected: Provider | null, onPick: (p: Provider) => void): HTMLElement {
  const root = el('div', 'wizard-providers');
  root.setAttribute('role', 'group');
  root.setAttribute('aria-label', t('wizard.provider_title'));
  const tiles = new Map<Provider, HTMLButtonElement>();
  const mark = (p: Provider | null): void => {
    for (const [id, tile] of tiles) tile.setAttribute('aria-pressed', String(id === p));
  };
  const entries: Array<[Provider, string, string]> = [
    ['gmail', 'Gmail', t('wizard.provider_gmail_note')],
    ['imap', t('wizard.provider_other'), t('wizard.provider_other_note')],
  ];
  for (const [id, name, note] of entries) {
    const tile = button('', 'wizard-tile');
    tile.dataset.provider = id;
    tile.append(el('strong', undefined, name), el('small', undefined, note));
    tile.addEventListener('click', () => {
      mark(id);
      onPick(id);
    });
    tiles.set(id, tile);
    root.append(tile);
  }
  mark(selected);
  return root;
}

interface SignIn {
  root: HTMLElement;
  title: string;
  /** The current input, with the optional SMTP part only when its host is filled in. */
  input(): AddAccountInput;
  /** True once a test of exactly the current input succeeded. */
  ready(): boolean;
  showError(text: string | null): void;
  wipe(): void;
}

function createSignIn(provider: Provider, onChange: () => void): SignIn {
  const preset = providerDefaults(provider);
  const gmailProvider = provider === 'gmail';

  const address = textInput('email', { required: true });
  const password = textInput('password', { required: true });
  const host = textInput('text', { required: true });
  const port = textInput('number', { required: true });
  const username = textInput('text', { required: true });
  const smtpHost = textInput('text');
  const smtpPort = textInput('number');
  const smtpSecurity = el('select');
  for (const [value, text] of [['tls', 'SSL/TLS'], ['starttls', 'STARTTLS']] as const) {
    const o = el('option', undefined, text);
    o.value = value;
    smtpSecurity.append(o);
  }
  for (const p of [port, smtpPort]) {
    p.min = '1';
    p.max = '65535';
  }
  host.value = preset?.imapHost ?? '';
  port.value = String(preset?.imapPort ?? 993);
  smtpHost.value = preset?.smtpHost ?? '';
  smtpPort.value = String(preset?.smtpPort ?? 465);
  smtpSecurity.value = preset?.smtpSecurity ?? 'tls';

  // The SMTP host follows the IMAP host and the username follows the address until edited.
  let smtpEdited = preset !== null;
  let usernameEdited = false;
  smtpHost.addEventListener('input', () => { smtpEdited = true; });
  host.addEventListener('input', () => {
    if (!smtpEdited) smtpHost.value = defaultSmtpHost(host.value);
  });
  username.addEventListener('input', () => { usernameEdited = true; });
  address.addEventListener('input', () => {
    if (!usernameEdited) username.value = address.value;
  });

  const manual = el('div', 'wizard-manual');
  manual.hidden = gmailProvider;
  manual.append(
    field(t('account_form.imap_server'), host, 'wizard-imap-host'),
    field(t('account_form.port'), port, 'wizard-imap-port'),
    field(t('account_form.username'), username, 'wizard-username'),
    el('p', 'muted', t('wizard.manual_smtp')),
    field(t('account_form.smtp_server'), smtpHost, 'wizard-smtp-host'),
    field(t('account_form.smtp_port'), smtpPort, 'wizard-smtp-port'),
    field(t('account_form.encryption'), smtpSecurity, 'wizard-smtp-security'),
  );
  const toggle = button(t('wizard.manual'), 'wizard-link');
  toggle.hidden = !gmailProvider;
  toggle.setAttribute('aria-expanded', 'false');
  toggle.addEventListener('click', () => {
    manual.hidden = !manual.hidden;
    toggle.textContent = manual.hidden ? t('wizard.manual') : t('wizard.manual_hide');
    toggle.setAttribute('aria-expanded', String(!manual.hidden));
  });

  // The app-password explanation for Gmail, with the way to the help page.
  const hint = el('p', 'wizard-hint');
  hint.hidden = !gmailProvider;
  const helpStatus = el('span', 'wizard-help-status');
  helpStatus.setAttribute('role', 'status');
  const helpLink = el('a', 'wizard-help-link', t('wizard.how_to'));
  helpLink.href = APP_PASSWORD_URL;
  helpLink.addEventListener('click', (ev) => {
    ev.preventDefault();
    void copyText(APP_PASSWORD_URL).then((copied) => {
      helpStatus.textContent = t(copied ? 'wizard.how_to_copied' : 'wizard.how_to_url', { url: APP_PASSWORD_URL });
    });
  });
  hint.append(`${t('wizard.app_password_hint')} `, helpLink, ' ', helpStatus);

  const ok = el('div', 'wizard-alert ok');
  ok.setAttribute('role', 'status');
  const warn = el('div', 'wizard-alert warn');
  warn.setAttribute('role', 'status');
  const err = el('div', 'wizard-alert err');
  err.setAttribute('role', 'alert');
  for (const a of [ok, warn, err]) a.hidden = true;

  const test = button(t('wizard.test'), 'primary');
  const passwordRow = el('div', 'wizard-pw');
  passwordRow.append(password, test);
  const passwordField = el('div', 'field');
  const passwordLabel = el('label', undefined, gmailProvider ? t('wizard.app_password') : t('wizard.password'));
  passwordLabel.htmlFor = 'wizard-password';
  password.id = 'wizard-password';
  passwordField.append(passwordLabel, passwordRow);

  const form = el('form', 'wizard-form');
  form.noValidate = true;
  form.append(
    field(t('wizard.address'), address, 'wizard-address'),
    passwordField, hint, toggle, manual, ok, warn, err,
  );

  const input = (): AddAccountInput => {
    const withSmtp = smtpHost.value.trim() !== '';
    return {
      address: address.value.trim(),
      imap_host: host.value.trim(),
      imap_port: Number(port.value),
      username: (username.value || address.value).trim(),
      password: password.value,
      ...(withSmtp
        ? {
          smtp_host: smtpHost.value.trim(),
          smtp_port: Number(smtpPort.value),
          smtp_security: smtpSecurity.value as SmtpSecurity,
        }
        : {}),
    };
  };
  // Only the typed values the test was run with count; any later edit takes the success away.
  let checkedKey: string | null = null;
  let check: AccountCheck | null = null;
  const keyOf = (): string => JSON.stringify(input());

  function showResult(): void {
    ok.hidden = warn.hidden = true;
    if (!check) return;
    const mails = mailCount(check.inbox_messages);
    ok.textContent = t(check.smtp === 'ok' ? 'wizard.check_ok_smtp' : 'wizard.check_ok', { mails, folders: check.folders });
    ok.hidden = false;
    if (check.smtp === 'failed') {
      warn.textContent = t('wizard.check_smtp_failed');
      warn.hidden = false;
    }
  }
  function showError(text: string | null, withHelp = false): void {
    err.replaceChildren();
    if (text) {
      err.append(el('p', undefined, text));
      if (withHelp) err.append(el('p', undefined, t('wizard.how_to_url', { url: APP_PASSWORD_URL })));
    }
    err.hidden = !text;
  }

  const edited = (): void => {
    if (checkedKey !== null && checkedKey !== keyOf()) {
      checkedKey = null;
      check = null;
      showResult();
    }
    showError(null);
    onChange();
  };
  form.addEventListener('input', edited);
  form.addEventListener('change', edited);

  async function runTest(): Promise<void> {
    if (test.disabled) return;
    showError(null);
    const invalid = validateForm(port.value, password.value)
      ?? (smtpHost.value.trim() !== '' && validateForm(smtpPort.value, 'x') !== null ? t('account_form.smtp_port_invalid') : null);
    if (invalid) {
      showError(invalid);
      return;
    }
    const sent = input();
    const key = JSON.stringify(sent);
    test.disabled = true;
    test.textContent = t('wizard.testing');
    try {
      const result = await api.checkAccount(sent);
      // The values changed while the server was asked: this answer is about something else.
      if (key !== keyOf()) return;
      check = result;
      checkedKey = key;
      showResult();
    } catch (e) {
      if (key !== keyOf()) return;
      const refused = typeof e === 'object' && e !== null && (e as { code?: unknown }).code === 'auth';
      if (refused && (gmailProvider || isGmailHost(sent.imap_host))) showError(t('wizard.gmail_auth'), true);
      else showError(errorText(e));
    } finally {
      test.disabled = false;
      test.textContent = t('wizard.test');
      onChange();
    }
  }
  test.addEventListener('click', () => void runTest());
  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    void runTest();
  });

  return {
    root: form,
    title: t(gmailProvider ? 'wizard.signin_title_gmail' : 'wizard.signin_title_other'),
    input,
    ready: () => checkedKey !== null && checkedKey === keyOf(),
    showError: (text) => showError(text),
    wipe() {
      password.value = '';
      checkedKey = null;
      check = null;
    },
  };
}

/**
 * Steps 2 and 3 of the wizard (provider, sign in); the add-account dialog uses the same flow.
 * Nothing is saved before `add()`. The typed password lives only in the sign-in field until then.
 */
export interface ConnectFlow {
  provider(): Provider | null;
  providerView(onChange: () => void): HTMLElement;
  /** The sign-in form for the chosen provider (kept while going back and forth). */
  signInView(onChange: () => void): { root: HTMLElement; title: string };
  /** True once the tested input is unchanged: only then may the account be added. */
  canAdd(): boolean;
  /** Adds the tested account; the error is shown in the form and `null` returned. */
  add(): Promise<AccountStatus | null>;
  /** Forgets the typed values (also the password). */
  discard(): void;
}

export function createConnectFlow(): ConnectFlow {
  let provider: Provider | null = null;
  let signIn: SignIn | null = null;
  let adding = false;
  // The footer of the step shown now; it is built again when the step is drawn again.
  let notify = (): void => {};
  return {
    provider: () => provider,
    providerView(onChange) {
      notify = onChange;
      return providerView(provider, (p) => {
        if (p !== provider) {
          signIn?.wipe();
          signIn = null;
        }
        provider = p;
        notify();
      });
    },
    signInView(onChange) {
      if (provider === null) throw new Error('no provider chosen');
      notify = onChange;
      signIn ??= createSignIn(provider, () => notify());
      return signIn;
    },
    canAdd: () => !adding && signIn !== null && signIn.ready(),
    async add() {
      if (adding || !signIn?.ready()) return null;
      adding = true;
      const current = signIn;
      try {
        const account = await api.addAccount(current.input());
        current.wipe();
        signIn = null;
        return account;
      } catch (e) {
        current.showError(errorText(e));
        return null;
      } finally {
        adding = false;
      }
    },
    discard() {
      signIn?.wipe();
      signIn = null;
    },
  };
}
