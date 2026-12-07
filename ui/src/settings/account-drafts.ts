import { api, type AccountSettings } from '../api';
import { el } from '../dom';
import { t } from '../i18n';
import type { AccountContext, SectionBuilder } from './account-context';
import { field, section, submitButton, switchControl, textInput } from './controls';

/** The section „Entwürfe von Agents“: drafts unread and with a keyword (a tag in Thunderbird). */
export function createDraftsSection(ctx: AccountContext): SectionBuilder {
  const { accountId, run, sectionError } = ctx;

  function draftsSection(s: AccountSettings): HTMLElement {
    const sec = section(t('drafts.title'), 'set-drafts-title');
    const form = el('form', 'settings-form');
    form.noValidate = true;
    const err = sectionError('drafts');
    const unread = switchControl('set-draft-unread', t('drafts.unread'));
    unread.checked = s.draft_unread;
    const keyword = textInput();
    keyword.maxLength = 40;
    keyword.placeholder = 'mailbrain';
    keyword.value = s.draft_keyword ?? '';
    form.append(
      unread,
      el('p', 'muted', t('drafts.unread_hint')),
      field(t('drafts.keyword'), keyword, 'set-draft-keyword'),
      el('p', 'muted', t('drafts.keyword_hint')),
      submitButton(t('common.save')),
      err,
    );
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      const k = keyword.value.trim();
      void run(() => api.setDraftMarking(accountId, unread.checked, k === '' ? null : k), 'drafts', { keep: false });
    });
    sec.append(form);
    return sec;
  }

  return draftsSection;
}
