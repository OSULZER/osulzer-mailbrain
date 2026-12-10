import { api, errorText, type SpamSettings } from '../api';
import { button, el, errorLine, keepFocus, setError } from '../dom';
import { t } from '../i18n';
import { latestAnswer } from '../latest';
import { createRatings } from './account-spam-ratings';
import { field, section, switchControl, textInput } from './controls';

const THRESHOLD_MIN = 50;
const THRESHOLD_MAX = 100;
const THRESHOLD_STEP = 5;

/** The junk folder in use, or why the filter moves nothing; `null`: a folder is in use. */
function junkProblem(s: SpamSettings): string | null {
  if (s.junk_folder === null) return t('spam.junk_missing');
  return s.junk_is_inbox ? t('spam.junk_is_inbox') : null;
}

/** A muted line with a text and a button that opens another settings page. */
function lineWithLink(text: string, linkText: string, id: string, open: () => void): HTMLElement {
  const line = el('p', 'muted');
  const link = button(linkText);
  link.id = id;
  link.addEventListener('click', open);
  line.append(`${text} `, link);
  return line;
}

/**
 * The account page „Spam-Filter“: the switch of this account, the junk folder in use, the notice
 * for an endpoint that is not private, the mails still waiting for the check, what is checked, the
 * threshold slider, the sound switch (for all accounts), and the list of the latest ratings.
 * Its own mount like the style page, since its state is not part of the account settings.
 * Returns the dispose function.
 */
export function mountSpamSettings(
  root: HTMLElement, account: { id: number; address: string }, openLlm: () => void, openFolders: () => void,
): () => void {
  const accountId = account.id;
  let disposed = false;
  let settings: SpamSettings | null = null;
  /** The error of the section; it survives a re-render. */
  let error: string | null = null;
  const filterCalls = latestAnswer();
  const thresholdCalls = latestAnswer();
  const ratings = createRatings(accountId);

  const loadError = errorLine();
  // The section is rebuilt on every change; the list of ratings keeps its own element.
  const host = el('div');
  root.append(loadError, host, ratings.root);
  let shown: HTMLElement | null = null;
  /** The alert element of the shown section. */
  let shownError: HTMLElement | null = null;

  function render(): void {
    if (disposed || !settings) return;
    const s = settings;
    const sec = section(t('account.page_spam'), 'set-spam-title');
    const err = errorLine();
    setError(err, error);
    shownError = err;

    const filter = switchControl('set-spam-filter', t('spam.switch'));
    filter.checked = s.enabled;
    // Switching off needs no endpoint, so a filter that is on can always be switched off.
    filter.disabled = !s.endpoint_set && !s.enabled;
    filter.addEventListener('change', () => void setFilter(filter.checked));
    sec.append(filter);
    if (!s.endpoint_set) {
      sec.append(lineWithLink(t('spam.no_endpoint'), t('spam.go_to_llm'), 'set-spam-open-llm', openLlm));
    } else if (!s.endpoint_private) {
      sec.append(el('p', 'warning', t('spam.notice')));
    }
    if (s.enabled && s.waiting > 0) sec.append(el('p', 'muted', t('spam.waiting', { n: s.waiting })));
    const problem = junkProblem(s);
    sec.append(problem === null
      ? el('p', 'muted', t('spam.junk_folder', { path: s.junk_folder ?? '' }))
      : lineWithLink(problem, t('spam.go_to_folders'), 'set-spam-open-folders', openFolders));
    sec.append(el('p', 'muted', t('spam.what')), el('p', 'muted', t('spam.what_move')));

    sec.append(thresholdControl(s.threshold));

    const sound = switchControl('set-spam-sound', t('spam.sound'));
    sound.checked = s.sound;
    sound.addEventListener('change', () => void setSound(sound.checked));
    sec.append(sound, err);

    const old = shown;
    shown = sec;
    if (old) keepFocus(old, () => { old.replaceWith(sec); return sec; });
    else host.append(sec);
    ratings.setThreshold(s.threshold);
  }

  /** The slider „Verschieben ab n %“: the label follows while dragging, the value is saved on release. */
  function thresholdControl(value: number): HTMLElement {
    const wrap = el('div');
    const slider = textInput('range');
    slider.min = String(THRESHOLD_MIN);
    slider.max = String(THRESHOLD_MAX);
    slider.step = String(THRESHOLD_STEP);
    slider.value = String(value);
    const box = field(t('spam.threshold', { n: value }), slider, 'set-spam-threshold');
    const label = box.querySelector('label')!;
    label.id = 'set-spam-threshold-label';
    slider.addEventListener('input', () => {
      label.textContent = t('spam.threshold', { n: slider.value });
    });
    slider.addEventListener('change', () => void setThreshold(Number(slider.value)));
    wrap.append(box, el('p', 'muted', t('spam.threshold_hint')));
    return wrap;
  }

  function showError(text: string | null): void {
    error = text;
    render();
  }

  /** A new call starts: the error of an earlier one no longer applies. */
  function clearError(): void {
    error = null;
    if (shownError) setError(shownError, null);
  }

  async function setFilter(on: boolean): Promise<void> {
    const mine = filterCalls.start();
    clearError();
    try {
      const fresh = await api.setSpamFilter(accountId, on);
      if (disposed || !filterCalls.accept(mine)) return;
      settings = fresh;
      render();
    } catch (e) {
      // A newer call answers for the switch; this one only puts it back to what is saved.
      if (disposed || !filterCalls.isNewest(mine)) return;
      showError(errorText(e));
    }
  }

  async function setThreshold(value: number): Promise<void> {
    const mine = thresholdCalls.start();
    clearError();
    try {
      const fresh = await api.setSpamThreshold(accountId, value);
      if (disposed || !thresholdCalls.accept(mine)) return;
      settings = fresh;
      render();
    } catch (e) {
      // The refresh puts the slider back to what is saved.
      if (disposed || !thresholdCalls.isNewest(mine)) return;
      showError(errorText(e));
    }
  }

  async function setSound(on: boolean): Promise<void> {
    clearError();
    try {
      await api.setSpamSound(on);
      if (disposed || !settings) return;
      settings = { ...settings, sound: on };
      render();
    } catch (e) {
      if (disposed) return;
      showError(errorText(e));
    }
  }

  void (async () => {
    try {
      const fresh = await api.getSpamSettings(accountId);
      if (disposed) return;
      settings = fresh;
      render();
    } catch (e) {
      if (!disposed) setError(loadError, errorText(e));
    }
  })();

  return () => {
    disposed = true;
    ratings.dispose();
    root.replaceChildren();
  };
}
