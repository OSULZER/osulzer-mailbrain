import type { AccessLevel } from './api';
import { el } from './dom';
import { t } from './i18n';

const LEVELS: AccessLevel[] = [0, 1, 2, 3];

/**
 * The dropdown for the level of one agent on one mailbox: 0 no access, 1 read, 2 drafts, 3 full.
 * `onChange` gets the chosen level; the caller saves it and puts the old value back on failure.
 * `name` is the accessible name (for example the mailbox address) where no `<label>` names it.
 */
export function createLevelSelect(
  level: AccessLevel, onChange: (level: AccessLevel) => void, name?: string,
): HTMLSelectElement {
  const select = el('select');
  if (name !== undefined) select.setAttribute('aria-label', name);
  for (const l of LEVELS) {
    const option = el('option', undefined, `${l} ${t(`rights.level_${l}`)}`);
    option.value = String(l);
    select.append(option);
  }
  select.value = String(level);
  select.addEventListener('change', () => onChange(Number(select.value) as AccessLevel));
  return select;
}
