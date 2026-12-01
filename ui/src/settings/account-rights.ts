import { api, type AccountSettings } from '../api';
import { button, el } from '../dom';
import { t } from '../i18n';
import type { AccountContext, SectionBuilder } from './account-context';
import { field, section, submitButton, textInput } from './controls';

type Level = 1 | 2 | 3;

const LEVELS: Level[] = [1, 2, 3];

/** Public mail providers: a domain entry for one of them would allow mails to anyone. */
const FREE_MAIL_DOMAINS = new Set([
  'gmail.com', 'googlemail.com', 'outlook.com', 'hotmail.com', 'live.com', 'msn.com', 'yahoo.com',
  'yahoo.de', 'gmx.at', 'gmx.de', 'gmx.net', 'gmx.ch', 'web.de', 'icloud.com', 'me.com', 'aol.com',
  'proton.me', 'protonmail.com', 'mail.com', 't-online.de', 'a1.net', 'aon.at', 'chello.at',
]);

/** The confirmation texts for an entry as typed: the question and, for free-mail domains, a warning. */
function recipientConfirmTexts(entry: string): { question: string; warning: string | null } {
  if (entry.startsWith('@')) {
    const domain = entry.slice(1).trim().toLowerCase();
    return {
      question: t('rights.domain_question', { domain }),
      warning: FREE_MAIL_DOMAINS.has(domain)
        ? t('rights.free_mail_warning', { domain })
        : null,
    };
  }
  return {
    question: t('rights.address_question', { entry }),
    warning: null,
  };
}

/** The page „Rechte & Empfänger“: permission level and allowed recipients. */
export function createRightsSections(ctx: AccountContext): { level: SectionBuilder; recipients: SectionBuilder } {
  const { accountId, run, render: renderSection, sectionError, setSectionError } = ctx;
  let pendingLevel: Level | null = null;
  /** The recipient entry (as submitted) waiting for its confirmation; `null` when none. */
  let pendingRecipient: string | null = null;

  /** A confirmation for a level that is not higher than the saved one is obsolete. */
  function dropStaleConfirm(): void {
    const settings = ctx.settings();
    if (pendingLevel !== null && settings && pendingLevel <= settings.permission_level) pendingLevel = null;
  }

  function levelSection(s: AccountSettings): HTMLElement {
    const sec = section(t('rights.title'), 'set-level-title');
    const err = sectionError('level');
    const group = el('div', 'radio-group');
    group.setAttribute('role', 'radiogroup');
    group.setAttribute('aria-labelledby', 'set-level-title');
    for (const level of LEVELS) {
      const row = el('label', 'radio');
      const radio = el('input');
      radio.type = 'radio';
      radio.name = 'permission-level';
      radio.value = String(level);
      radio.id = `set-level-${level}`;
      // While a confirmation is open the radio still shows the old level.
      radio.checked = level === s.permission_level;
      radio.addEventListener('change', () => {
        if (!radio.checked) return;
        setSectionError('level', null);
        if (level > s.permission_level) {
          pendingLevel = level;
          renderSection('level');
        } else {
          pendingLevel = null;
          void run(() => api.setPermissionLevel(accountId, level), 'level', { after: dropStaleConfirm });
        }
      });
      row.append(radio, el('span', undefined, `${level} – ${t(`rights.level_${level}`)}`));
      group.append(row);
    }
    sec.append(group);

    if (pendingLevel !== null) {
      const target = pendingLevel;
      const text = t(`rights.confirm_${target}`);
      const box = el('div', 'confirm');
      box.setAttribute('role', 'group');
      box.setAttribute('aria-label', t('rights.raise_label'));
      const yes = button(t('rights.raise'), 'primary');
      const no = button(t('common.cancel'));
      yes.addEventListener('click', () => {
        yes.disabled = true;
        void run(() => api.setPermissionLevel(accountId, target), 'level', {
          // Only this confirmation: a newer one the user opened meanwhile stays.
          after: () => {
            if (pendingLevel === target) pendingLevel = null;
            dropStaleConfirm();
          },
        }).then((ok) => {
          if (!ok) yes.disabled = false;
        });
      });
      no.addEventListener('click', () => {
        pendingLevel = null;
        renderSection('level');
      });
      const actions = el('div', 'actions');
      actions.append(yes, no);
      box.append(el('p', undefined, t('rights.raise_question', { text })), actions);
      sec.append(box);
    }
    sec.append(err);
    return sec;
  }

  function recipientsSection(s: AccountSettings): HTMLElement {
    const sec = section(t('rights.recipients_title'), 'set-rcpt-title');
    const err = sectionError('recipients');
    if (s.allowed_recipients.length === 0) sec.append(el('p', 'muted', t('rights.recipients_none')));
    else {
      const list = el('ul', 'plain-list');
      for (const r of s.allowed_recipients) {
        const li = el('li', 'recipient');
        li.append(el('span', 'recipient-entry', r.entry));
        const rm = button(t('status.confirm_remove'));
        rm.id = `set-rcpt-${r.id}-remove`;
        rm.setAttribute('aria-label', t('rights.remove_aria', { entry: r.entry }));
        rm.addEventListener('click', () => void run(() => api.removeAllowedRecipient(accountId, r.id), 'recipients'));
        li.append(rm);
        list.append(li);
      }
      sec.append(list);
    }
    const form = el('form', 'settings-form');
    form.noValidate = true;
    const entry = textInput();
    entry.placeholder = t('rights.entry_placeholder');
    form.append(field(t('rights.entry_label'), entry, 'set-rcpt-entry'), submitButton(t('common.add')));
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      setSectionError('recipients', null);
      const value = entry.value.trim();
      // Nothing to confirm for an empty entry: the backend answers with its hint.
      if (value === '') {
        pendingRecipient = null;
        void run(() => api.addAllowedRecipient(accountId, entry.value), 'recipients', { keep: false });
        return;
      }
      pendingRecipient = value;
      renderSection('recipients');
    });
    // The confirmation belongs to the text it was opened for: editing the entry closes it.
    entry.addEventListener('input', () => {
      if (pendingRecipient === null) return;
      pendingRecipient = null;
      sec.querySelector('.confirm')?.remove();
    });
    sec.append(form);
    if (pendingRecipient !== null) {
      const target = pendingRecipient;
      const texts = recipientConfirmTexts(target);
      const box = el('div', 'confirm');
      box.setAttribute('role', 'group');
      box.setAttribute('aria-label', t('rights.add_label'));
      const yes = button(t('common.add'), 'primary');
      const no = button(t('common.cancel'));
      yes.addEventListener('click', () => {
        // The entry was edited (or the confirmation cancelled) since this one opened.
        if (pendingRecipient !== target) return;
        yes.disabled = true;
        void run(() => api.addAllowedRecipient(accountId, target), 'recipients', {
          keep: false,
          after: () => { if (pendingRecipient === target) pendingRecipient = null; },
        }).then((ok) => {
          if (!ok) yes.disabled = false;
        });
      });
      no.addEventListener('click', () => {
        pendingRecipient = null;
        renderSection('recipients');
      });
      const actions = el('div', 'actions');
      actions.append(yes, no);
      if (texts.warning) {
        box.append(el('p', 'warning', texts.warning));
      }
      box.append(el('p', undefined, texts.question), actions);
      sec.append(box);
    }
    sec.append(el('p', 'muted', t('rights.draft_hint')), err);
    return sec;
  }

  return { level: levelSection, recipients: recipientsSection };
}
