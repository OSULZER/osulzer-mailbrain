import { api, type AccountSettings, type SmtpSecurity } from '../api';
import { el } from '../dom';
import { t } from '../i18n';
import type { AccountContext, SectionBuilder } from './account-context';
import { field, parseIntInRange, section, submitButton, textInput } from './controls';

const SMTP_DEFAULT_PORT = 465;

/** The page „Verbindung & Absender“: sender name and SMTP. */
export function createConnectionSections(ctx: AccountContext): { sender: SectionBuilder; smtp: SectionBuilder } {
  const { accountId, run, sectionError, setSectionError } = ctx;
  /** The last SMTP test succeeded and the section was not edited since. */
  let smtpOk = false;

  function senderSection(s: AccountSettings): HTMLElement {
    const sec = section(t('connection.sender_title'), 'set-sender-title');
    const form = el('form', 'settings-form');
    form.noValidate = true;
    const name = textInput();
    name.value = s.display_name ?? '';
    name.maxLength = 100;
    const err = sectionError('sender');
    const mail = el('select');
    for (const [value, label] of [['', t('lang.mail_like_ui')], ['de', t('lang.de')], ['en', t('lang.en')]] as const) {
      const o = el('option', undefined, label);
      o.value = value;
      mail.append(o);
    }
    mail.value = s.mail_language ?? '';
    // Saved on choosing; the name field is not part of this save, so its draft stays.
    mail.addEventListener('change', () => {
      void run(() => api.setMailLanguage(accountId, mail.value === '' ? null : (mail.value as 'de' | 'en')), 'sender');
    });
    form.append(field(t('connection.display_name'), name, 'set-display-name'), submitButton(t('common.save')));
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      const value = name.value.trim();
      void run(() => api.setDisplayName(accountId, value === '' ? null : value), 'sender', { keep: false });
    });
    // Not part of the name form: it saves on choosing and has no „Speichern“.
    const mailRow = el('div', 'settings-form');
    mailRow.append(field(t('lang.mail_label'), mail, 'set-mail-language'));
    sec.append(form, mailRow, err);
    return sec;
  }

  function smtpSection(s: AccountSettings): HTMLElement {
    const sec = section(t('connection.smtp_title'), 'set-smtp-title');
    const form = el('form', 'settings-form');
    form.noValidate = true;
    const host = textInput();
    host.value = s.smtp?.host ?? '';
    const port = textInput('number');
    port.min = '1';
    port.max = '65535';
    port.value = String(s.smtp?.port ?? SMTP_DEFAULT_PORT);
    const security = el('select');
    for (const [value, label] of [['tls', 'SSL/TLS'], ['starttls', 'STARTTLS']] as const) {
      const o = el('option', undefined, label);
      o.value = value;
      security.append(o);
    }
    if (s.smtp?.security === 'plain') {
      // Local test servers only; not offered as a choice.
      const o = el('option', undefined, t('connection.plain'));
      o.value = 'plain';
      o.disabled = true;
      security.append(o);
    }
    security.value = s.smtp?.security ?? 'tls';
    const save = submitButton(t('connection.save_test'));
    const err = sectionError('smtp');
    const ok = el('p', 'success', t('connection.smtp_ok'));
    ok.setAttribute('role', 'status');
    ok.hidden = !smtpOk;
    form.append(
      field(t('account_form.smtp_server'), host, 'set-smtp-host'),
      field(t('account_form.port'), port, 'set-smtp-port'),
      field(t('account_form.encryption'), security, 'set-smtp-security'),
      save, ok, err,
    );
    // Any edit makes the message obsolete.
    const dropOk = () => {
      smtpOk = false;
      ok.hidden = true;
    };
    form.addEventListener('input', dropOk);
    form.addEventListener('change', dropOk);
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      if (save.disabled) return;
      if (host.value.trim() === '') {
        setSectionError('smtp', t('connection.host_missing'));
        return;
      }
      const n = parseIntInRange(port.value, 1, 65535);
      if (n === null) {
        setSectionError('smtp', t('connection.port_range'));
        return;
      }
      dropOk();
      save.disabled = true;
      save.textContent = t('account_form.checking');
      void run(
        () => api.saveSmtp(accountId, host.value.trim(), n, security.value as SmtpSecurity, true),
        'smtp', { keep: false, after: () => { smtpOk = true; } },
      ).then((ok) => {
        if (!ok) {
          save.disabled = false;
          save.textContent = t('connection.save_test');
        }
      });
    });
    sec.append(form);
    return sec;
  }

  return { sender: senderSection, smtp: smtpSection };
}
