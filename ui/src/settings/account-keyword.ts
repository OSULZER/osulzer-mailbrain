import { api, errorText, type AccountSettings } from '../api';
import { button, el, errorLine, setError } from '../dom';
import { t } from '../i18n';
import type { AccountContext, SectionBuilder } from './account-context';
import { section } from './controls';

/** The page „Bearbeitet-Markierung“: the server keyword and marking all earlier mails. */
export function createKeywordSection(ctx: AccountContext): SectionBuilder {
  const { accountId, run, render: renderSection, sectionError, setSectionError } = ctx;
  /** „Bisherige Mails als bearbeitet markieren“: confirmation open, running, last result or error. */
  let confirmMarkAll = false;
  let markAllBusy = false;
  let markAllDone: string | null = null;
  let markAllError: string | null = null;

  function keywordSection(s: AccountSettings): HTMLElement {
    const sec = section(t('keyword.title'), 'set-kw-title');
    const err = sectionError('keyword');
    const row = el('label', 'radio');
    const box = el('input');
    box.type = 'checkbox';
    box.id = 'set-processed-keyword';
    box.checked = s.processed_keyword;
    const saved = s.processed_keyword;
    box.addEventListener('change', () => {
      void run(() => api.setProcessedKeyword(accountId, box.checked), 'keyword').then((ok) => {
        // Refused: back to what is saved (the error stays visible).
        if (!ok) box.checked = saved;
      });
    });
    row.append(box, el('span', undefined, t('keyword.label')));
    sec.append(row, el('p', 'muted', t('keyword.hint')), markAllBlock(), err);
    return sec;
  }

  /** „Bisherige Mails als bearbeitet markieren“ with an inline confirmation; local only. */
  function markAllBlock(): HTMLElement {
    const block = el('div', 'mark-all');
    const err = errorLine();
    setError(err, markAllError);
    if (confirmMarkAll) {
      const box = el('div', 'confirm');
      box.setAttribute('role', 'group');
      box.setAttribute('aria-label', t('keyword.mark_all'));
      const yes = button(t('keyword.mark'), 'primary');
      const no = button(t('common.cancel'));
      yes.disabled = markAllBusy;
      yes.addEventListener('click', () => { void markAll(); });
      no.addEventListener('click', () => {
        confirmMarkAll = false;
        renderSection('keyword');
      });
      const actions = el('div', 'actions');
      actions.append(yes, no);
      box.append(el('p', undefined, t('keyword.mark_all_confirm')), actions);
      block.append(box);
    } else {
      const start = button(t('keyword.mark_all'));
      start.addEventListener('click', () => {
        confirmMarkAll = true;
        markAllDone = null;
        markAllError = null;
        // A refused checkbox change belongs to an earlier action.
        setSectionError('keyword', null);
        renderSection('keyword');
      });
      block.append(start);
    }
    if (markAllDone) {
      const done = el('p', 'muted', markAllDone);
      done.setAttribute('role', 'status');
      block.append(done);
    }
    block.append(el('p', 'muted', t('keyword.mark_all_hint')), err);
    return block;
  }

  async function markAll(): Promise<void> {
    if (markAllBusy) return;
    markAllBusy = true;
    renderSection('keyword');
    try {
      const n = await api.markAllProcessed(accountId);
      if (ctx.isDisposed()) return;
      markAllDone = t('keyword.done', { n });
    } catch (e) {
      if (ctx.isDisposed()) return;
      markAllError = errorText(e);
    }
    markAllBusy = false;
    confirmMarkAll = false;
    renderSection('keyword');
  }

  return keywordSection;
}
