import { api, errorText, type AccountSettings } from '../api';
import { button, el, errorLine, setError } from '../dom';
import { t } from '../i18n';
import type { AccountContext, SectionBuilder } from './account-context';
import { field, section, switchControl, textInput } from './controls';

/** The page „Bearbeitet-Markierung“: the server keyword, the agent mail keyword and marking all earlier mails. */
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
    const box = switchControl('set-processed-keyword', t('keyword.label'));
    box.checked = s.processed_keyword;
    const saved = s.processed_keyword;
    box.addEventListener('change', () => {
      void run(() => api.setProcessedKeyword(accountId, box.checked), 'keyword').then((ok) => {
        // Refused: back to what is saved (the error stays visible).
        if (!ok) box.checked = saved;
      });
    });
    sec.append(box, el('p', 'muted', t('keyword.hint')), markAllBlock(), err);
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

/** What the server accepts as the keyword for agent mail (same rule as the backend). */
export const AGENT_KEYWORD_PATTERN = /^[A-Za-z0-9_$-]{1,64}$/;

/** „Schlagwort für Agent-Mails“: one text field that saves on change. */
export function createAgentKeywordSection(ctx: AccountContext): SectionBuilder {
  const { accountId, run, sectionError, setSectionError } = ctx;
  return (s: AccountSettings): HTMLElement => {
    const sec = section(t('agent_keyword.title'), 'set-agent-kw-title');
    const err = sectionError('agent_keyword');
    const input = textInput();
    input.value = s.agent_keyword ?? '';
    input.spellcheck = false;
    const saved = s.agent_keyword ?? '';
    input.addEventListener('change', () => {
      const value = input.value.trim();
      if (value === saved) {
        // Back to the saved value: an earlier validation error no longer applies.
        setSectionError('agent_keyword', null);
        return;
      }
      if (value === '') {
        void run(() => api.setAgentKeyword(accountId, null), 'agent_keyword', { keep: false });
        return;
      }
      if (!AGENT_KEYWORD_PATTERN.test(value)) {
        setSectionError('agent_keyword', t('msg.agent_keyword_invalid'));
        return;
      }
      setSectionError('agent_keyword', null);
      void run(() => api.setAgentKeyword(accountId, value), 'agent_keyword', { keep: false });
    });
    sec.append(
      field(t('agent_keyword.label'), input, 'set-agent-keyword'),
      el('p', 'muted', t('agent_keyword.what')),
      el('p', 'muted', t('agent_keyword.rules')),
      el('p', 'muted', t('agent_keyword.hint')),
      err,
    );
    return sec;
  };
}
