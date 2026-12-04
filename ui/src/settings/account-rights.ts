import { api, errorText, type AccountSettings, type AgentAccess } from '../api';
import { createLevelSelect } from '../access-select';
import { button, el } from '../dom';
import { t } from '../i18n';
import { latestAnswer } from '../latest';
import type { AccountContext, SectionBuilder } from './account-context';
import { field, section, submitButton, textInput } from './controls';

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

/** The page „Rechte & Empfänger“: the level of each agent on this mailbox and the allowed recipients. */
export function createRightsSections(ctx: AccountContext): { level: SectionBuilder; recipients: SectionBuilder } {
  const { accountId, run, render: renderSection, sectionError, setSectionError } = ctx;
  /** The agents with their level on this mailbox; `null` until loaded. */
  let agents: AgentAccess[] | null = null;
  const loads = latestAnswer();
  /** The recipient entry (as submitted) waiting for its confirmation; `null` when none. */
  let pendingRecipient: string | null = null;

  /** Loads the agent list once; a failure shows in the section and the next build tries again. */
  function loadAgents(): void {
    const mine = loads.start();
    api.getAccountAccess(accountId).then(
      (list) => {
        if (ctx.isDisposed() || !loads.accept(mine)) return;
        agents = list;
        renderSection('level');
      },
      (e) => {
        if (ctx.isDisposed() || !loads.isNewest(mine)) return;
        setSectionError('level', errorText(e));
      },
    );
  }

  function agentRow(a: AgentAccess): HTMLElement {
    const row = el('label', 'access-row');
    row.append(el('span', 'access-name', a.name));
    // Level 3 is confirmed in the select before this runs; a failed save puts the old level back.
    const select = createLevelSelect(a.level, (level) => {
      select.disabled = true;
      let saved = false;
      return run(async () => {
        try {
          await api.setAccess(a.client_id, accountId, level);
          saved = true;
        } finally {
          select.disabled = false;
        }
        a.level = level;
        // `run` wants settings back; nothing in them changed.
        return ctx.settings() as AccountSettings;
      }, 'level').then(() => saved);
    });
    select.id = `set-access-${a.client_id}`;
    row.append(select);
    return row;
  }

  function levelSection(): HTMLElement {
    const sec = section(t('rights.title'), 'set-level-title');
    const err = sectionError('level');
    if (agents === null) {
      loadAgents();
    } else if (agents.length === 0) {
      const hint = el('div', 'access-empty');
      hint.append(el('p', 'muted', t('rights.no_agents')));
      const go = button(t('rights.to_agents'));
      go.addEventListener('click', () => document.getElementById('nav-agents')?.click());
      hint.append(go);
      sec.append(hint);
    } else {
      sec.append(el('p', 'muted', t('rights.agents_hint')));
      const list = el('div', 'access-list');
      for (const a of agents) list.append(agentRow(a));
      sec.append(list);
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
