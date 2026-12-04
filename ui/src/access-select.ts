import type { AccessLevel } from './api';
import { button, el } from './dom';
import { t } from './i18n';

const LEVELS: AccessLevel[] = [0, 1, 2, 3];

/** The level that may send, move, flag and trash: choosing it needs a confirmation. */
const FULL: AccessLevel = 3;

/**
 * The dropdown for the level of one agent on one mailbox: 0 no access, 1 read, 2 drafts, 3 full.
 *
 * Levels 0 to 2 go to `onChange` at once. Level 3 first asks in place, below the row
 * (`.access-row`) that holds the select: until the user confirms, the select keeps showing the
 * level in effect and `onChange` is not called; cancelling just closes the question.
 *
 * `onChange` gets the chosen level. When it saves, it returns a promise of whether the save
 * worked; on `false` (or a rejection) the select goes back to the previous level.
 * `name` is the accessible name (for example the mailbox address) where no `<label>` names it.
 */
export function createLevelSelect(
  level: AccessLevel,
  onChange: (level: AccessLevel) => void | Promise<boolean>,
  name?: string,
): HTMLSelectElement {
  const select = el('select');
  if (name !== undefined) select.setAttribute('aria-label', name);
  for (const l of LEVELS) {
    const option = el('option', undefined, `${l} ${t(`rights.level_${l}`)}`);
    option.value = String(l);
    select.append(option);
  }
  /** The level in effect: saved, or chosen in a form that saves later. */
  let current = level;
  let question: HTMLElement | null = null;
  select.value = String(current);

  const closeQuestion = (): void => {
    question?.remove();
    question = null;
  };

  const apply = (next: AccessLevel): void => {
    const previous = current;
    current = next;
    select.value = String(next);
    const saved = onChange(next);
    if (saved === undefined) return;
    const undo = (): void => {
      // A newer choice made meanwhile stays.
      if (current !== next) return;
      current = previous;
      select.value = String(previous);
    };
    saved.then((ok) => { if (!ok) undo(); }, undo);
  };

  const ask = (): HTMLElement => {
    const box = el('div', 'confirm');
    box.setAttribute('role', 'group');
    box.setAttribute('aria-label', t('rights.raise_label'));
    const yes = button(t('rights.raise'), 'primary');
    const no = button(t('common.cancel'));
    yes.addEventListener('click', () => {
      closeQuestion();
      apply(FULL);
      select.focus();
    });
    no.addEventListener('click', () => {
      closeQuestion();
      select.focus();
    });
    const actions = el('div', 'actions');
    actions.append(yes, no);
    box.append(el('p', undefined, t('rights.raise_question')), actions);
    return box;
  };

  select.addEventListener('change', () => {
    closeQuestion();
    const next = Number(select.value) as AccessLevel;
    if (next === current) return;
    if (next === FULL) {
      select.value = String(current);
      question = ask();
      (select.closest('.access-row') ?? select).after(question);
      return;
    }
    apply(next);
  });
  return select;
}
