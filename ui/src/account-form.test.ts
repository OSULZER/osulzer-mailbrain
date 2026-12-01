import { beforeEach, expect, test, vi } from 'vitest';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  return { ...real, api: { ...real.api, addAccount: vi.fn() } };
});

const { api } = await import('./api');
const { createAccountForm, validateForm, providerDefaults, looksLikeGmail } = await import('./account-form');

beforeEach(() => vi.clearAllMocks());

test('port must be an integer from 1 to 65535', () => {
  for (const p of ['', '0', '65536', '99.5', '1e3', 'abc', '-1']) {
    expect(validateForm(p, 'pw'), p).toBe('Bitte einen gültigen Port angeben.');
  }
  for (const p of ['1', '993', '65535']) expect(validateForm(p, 'pw'), p).toBeNull();
});

test('password is required', () => {
  expect(validateForm('993', '')).toBe('Bitte das Passwort eingeben.');
});

function filledForm(port: string, password: string): HTMLFormElement {
  const form = createAccountForm(() => {}) as HTMLFormElement;
  const set = (id: string, v: string) => {
    form.querySelector<HTMLInputElement>(`#${id}`)!.value = v;
  };
  set('account-address', 'a@b.at');
  set('account-host', 'imap.b.at');
  set('account-port', port);
  set('account-username', 'a@b.at');
  set('account-password', password);
  return form;
}

test('invalid input is not sent and the password is kept', () => {
  const form = filledForm('70000', 'geheim');
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  expect(api.addAccount).not.toHaveBeenCalled();
  expect(form.querySelector<HTMLInputElement>('#account-password')!.value).toBe('geheim');
  expect(form.textContent).toContain('Bitte einen gültigen Port angeben.');
});

test('missing password is reported without calling the command', () => {
  const form = filledForm('993', '');
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  expect(api.addAccount).not.toHaveBeenCalled();
  expect(form.textContent).toContain('Bitte das Passwort eingeben.');
});

const input = (form: HTMLElement, id: string) => form.querySelector<HTMLInputElement>(`#${id}`)!;
const typeHost = (form: HTMLElement, value: string) => {
  const host = input(form, 'account-host');
  host.value = value;
  host.dispatchEvent(new Event('input'));
};

test('SMTP host follows the IMAP host (imap. -> smtp.) with port 465 in a collapsible section', () => {
  const form = createAccountForm(() => {});
  const details = form.querySelector('details')!;
  expect(details.querySelector('summary')!.textContent).toBe('Postausgang');
  expect(details.open).toBe(false);
  expect(details.contains(input(form, 'account-smtp-host'))).toBe(true);
  expect(input(form, 'account-smtp-port').value).toBe('465');
  typeHost(form, 'imap.firma.at');
  expect(input(form, 'account-smtp-host').value).toBe('smtp.firma.at');
  typeHost(form, 'mail.firma.at');
  expect(input(form, 'account-smtp-host').value).toBe('mail.firma.at');
});

test('an edited SMTP host is no longer overwritten', () => {
  const form = createAccountForm(() => {});
  typeHost(form, 'imap.firma.at');
  const smtp = input(form, 'account-smtp-host');
  smtp.value = 'relay.firma.at';
  smtp.dispatchEvent(new Event('input'));
  typeHost(form, 'imap.andere.at');
  expect(smtp.value).toBe('relay.firma.at');
});

test('the SMTP fields are sent with the account', async () => {
  vi.mocked(api.addAccount).mockResolvedValue({} as never);
  const form = filledForm('993', 'pw');
  typeHost(form, 'imap.b.at');
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  expect(api.addAccount).toHaveBeenCalledWith(expect.objectContaining({
    imap_host: 'imap.b.at', smtp_host: 'smtp.b.at', smtp_port: 465, smtp_security: 'tls',
  }));
});

test('an invalid SMTP port is reported and nothing is sent', () => {
  const form = filledForm('993', 'pw');
  typeHost(form, 'imap.b.at');
  input(form, 'account-smtp-port').value = '0';
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  expect(api.addAccount).not.toHaveBeenCalled();
  expect(form.textContent).toContain('Bitte einen gültigen SMTP-Port angeben.');
});

const HINT =
  'Gmail braucht ein App-Passwort: Google-Konto → Sicherheit → Bestätigung in zwei Schritten einschalten → App-Passwörter. Das normale Passwort funktioniert nicht.';
const provider = (form: HTMLElement) => form.querySelector<HTMLSelectElement>('#account-provider')!;
const choose = (form: HTMLElement, v: string) => {
  provider(form).value = v;
  provider(form).dispatchEvent(new Event('change'));
};
const type = (form: HTMLElement, id: string, v: string) => {
  const el = input(form, id);
  el.value = v;
  el.dispatchEvent(new Event('input'));
};

test('provider defaults', () => {
  expect(providerDefaults('gmail')).toEqual({
    imapHost: 'imap.gmail.com', imapPort: 993, imapSecurity: 'tls',
    smtpHost: 'smtp.gmail.com', smtpPort: 465, smtpSecurity: 'tls',
  });
  expect(providerDefaults('imap')).toBeNull();
});

test('looksLikeGmail matches gmail.com and googlemail.com case-insensitively', () => {
  expect(looksLikeGmail('x@GoogleMail.com')).toBe(true);
  expect(looksLikeGmail(' x@gmail.com ')).toBe(true);
  expect(looksLikeGmail('x@firma.at')).toBe(false);
  expect(looksLikeGmail('x@gmail.com.evil.at')).toBe(false);
});

test('choosing Gmail fills the six fields, follows the address and shows the hint', () => {
  const form = createAccountForm(() => {});
  expect(provider(form).value).toBe('imap');
  const hintEl = form.querySelector<HTMLElement>('.gmail-hint')!;
  expect(hintEl.hidden).toBe(true);
  choose(form, 'gmail');
  expect(input(form, 'account-host').value).toBe('imap.gmail.com');
  expect(input(form, 'account-port').value).toBe('993');
  expect(input(form, 'account-smtp-host').value).toBe('smtp.gmail.com');
  expect(input(form, 'account-smtp-port').value).toBe('465');
  expect((form.querySelector('#account-smtp-security') as HTMLSelectElement).value).toBe('tls');
  expect(hintEl.hidden).toBe(false);
  expect(hintEl.textContent).toBe(HINT);
  type(form, 'account-address', 'me@gmail.com');
  expect(input(form, 'account-username').value).toBe('me@gmail.com');
  type(form, 'account-username', 'other');
  type(form, 'account-address', 'me2@gmail.com');
  expect(input(form, 'account-username').value).toBe('other');
});

test('Andere with a gmail address suggests Gmail; the button applies it', () => {
  const form = createAccountForm(() => {});
  const suggestion = () => form.querySelector<HTMLElement>('.gmail-suggestion')!;
  type(form, 'account-address', 'x@firma.at');
  expect(suggestion().hidden).toBe(true);
  type(form, 'account-address', 'x@GoogleMail.com');
  expect(suggestion().hidden).toBe(false);
  expect(suggestion().textContent).toContain('Das sieht nach Gmail aus.');
  suggestion().querySelector('button')!.click();
  expect(provider(form).value).toBe('gmail');
  expect(input(form, 'account-host').value).toBe('imap.gmail.com');
  expect(suggestion().hidden).toBe(true);
});

test('a failed add keeps the password and shows the error', async () => {
  vi.mocked(api.addAccount).mockRejectedValue('Anmeldung fehlgeschlagen.');
  const form = filledForm('993', 'geheim');
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  await vi.waitFor(() => expect(form.textContent).toContain('Anmeldung fehlgeschlagen.'));
  expect(input(form, 'account-password').value).toBe('geheim');
});

test('a successful add clears the password and passes the account on', async () => {
  const account = { id: 7 } as never;
  vi.mocked(api.addAccount).mockResolvedValue(account);
  const onAdded = vi.fn();
  const f = createAccountForm(onAdded);
  const set = (id: string, v: string) => { input(f, id).value = v; };
  set('account-address', 'a@b.at'); set('account-host', 'imap.b.at'); set('account-port', '993');
  set('account-username', 'a@b.at'); set('account-password', 'geheim');
  f.dispatchEvent(new Event('submit', { cancelable: true }));
  await vi.waitFor(() => expect(onAdded).toHaveBeenCalledWith(account));
  expect(input(f, 'account-password').value).toBe('');
});

test('Abbrechen only appears with onCancel', () => {
  const none = createAccountForm(() => {});
  expect([...none.querySelectorAll('button')].some((b) => b.textContent === 'Abbrechen')).toBe(false);
  const onCancel = vi.fn();
  const form = createAccountForm(() => {}, { onCancel });
  const btn = [...form.querySelectorAll('button')].find((b) => b.textContent === 'Abbrechen')!;
  btn.click();
  expect(onCancel).toHaveBeenCalled();
});
