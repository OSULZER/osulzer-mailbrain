import { api, type AccountSettings } from '../api';
import { el } from '../dom';
import { t } from '../i18n';
import type { AccountContext, SectionBuilder } from './account-context';
import { countedTextArea, section, submitButton } from './controls';

/** The page „Anweisungen“: additional instructions for this account. */
export function createInstructionsSection(ctx: AccountContext): SectionBuilder {
  const { accountId, run, sectionError } = ctx;

  function instructionsSection(s: AccountSettings): HTMLElement {
    const sec = section(t('instructions.title'), 'set-acc-ins-title');
    const form = el('form', 'settings-form');
    form.noValidate = true;
    const err = sectionError('instructions');
    form.append(
      countedTextArea(s.instructions ?? '', 'set-acc-instructions', t('instructions.label')),
      submitButton(t('common.save')), err,
    );
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      const value = form.querySelector<HTMLTextAreaElement>('#set-acc-instructions')!.value.trim();
      void run(() => api.setAccountInstructions(accountId, value === '' ? null : value), 'instructions', { keep: false });
    });
    sec.append(form);
    return sec;
  }

  return instructionsSection;
}
