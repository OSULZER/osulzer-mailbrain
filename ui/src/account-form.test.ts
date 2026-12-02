import { expect, test } from 'vitest';
import { defaultSmtpHost, looksLikeGmail, providerDefaults, validateForm } from './account-form';

test('port must be an integer from 1 to 65535', () => {
  for (const p of ['', '0', '65536', '99.5', '1e3', 'abc', '-1']) {
    expect(validateForm(p, 'pw'), p).toBe('Bitte einen gültigen Port angeben.');
  }
  for (const p of ['1', '993', '65535']) expect(validateForm(p, 'pw'), p).toBeNull();
});

test('password is required', () => {
  expect(validateForm('993', '')).toBe('Bitte das Passwort eingeben.');
});

test('the SMTP host is suggested from the IMAP host', () => {
  expect(defaultSmtpHost('imap.firma.example.org')).toBe('smtp.firma.example.org');
  expect(defaultSmtpHost(' mail.firma.example.org ')).toBe('mail.firma.example.org');
});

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
  expect(looksLikeGmail('x@firma.example.org')).toBe(false);
  expect(looksLikeGmail('x@gmail.com.example.org')).toBe(false);
});
