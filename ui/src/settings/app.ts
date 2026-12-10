import {
  api, errorText, type AttachmentSettings, type InstructionsSettings,
} from '../api';
import { button, el, errorLine, keepFocus, setError } from '../dom';
import { t } from '../i18n';
import { latestAnswer, type LatestAnswer } from '../latest';
import { formatBytes } from '../status';
import { countedTextArea, field, parseIntInRange, section, submitButton, textInput } from './controls';

/** The three forms of the attachments page; they share one error line. */
type AttForm = 'limit' | 'dir' | 'cache';

/** An app-wide settings page: one persistent element, so drafts survive a page switch. */
export interface SettingsPage {
  root: HTMLElement;
  dispose(): void;
  /** Runs each time the cached page is shown again. */
  shown?(): void;
  /** Runs when the page is left but kept for later; typed secrets must not stay in it. */
  hidden?(): void;
}

/** Anhänge: loads on its own when created and does not depend on an account. */
export function createAttachmentSettings(): SettingsPage {
  let disposed = false;
  const attRoot = el('div', 'settings');
  const attLoadError = errorLine();
  const root = el('div', 'settings');
  root.append(attLoadError, attRoot);

  let att: AttachmentSettings | null = null;
  let attError: string | null = null;
  const attAnswers = latestAnswer();
  /** Per form: whether the same form was submitted again, which decides about an error. */
  const attCalls: Record<AttForm, LatestAnswer> = { limit: latestAnswer(), dir: latestAnswer(), cache: latestAnswer() };
  let confirmClear = false;
  /** Unsaved input; `null` shows the saved value. */
  let limitDraft: string | null = null;
  let dirDraft: string | null = null;

  /** Keeps what was typed into the inputs over the next rebuild of the section. */
  function captureDrafts(): void {
    const limit = attRoot.querySelector<HTMLInputElement>('#set-att-max');
    const dir = attRoot.querySelector<HTMLInputElement>('#set-att-dir');
    if (limit) limitDraft = limit.value;
    if (dir) dirDraft = dir.value;
  }

  /** Runs an attachment command; the answer is the fresh settings. Returns whether it succeeded. */
  async function runAtt(form: AttForm, call: () => Promise<AttachmentSettings>, after?: () => void): Promise<boolean> {
    captureDrafts();
    attError = null;
    const mine = attAnswers.start();
    const mineInForm = attCalls[form].start();
    try {
      const fresh = await call();
      if (disposed) return false;
      if (attAnswers.accept(mine)) att = fresh;
      else if (!(await reloadAtt())) return false;
      after?.();
      renderAtt();
      return true;
    } catch (e) {
      if (disposed) return false;
      // A newer call of this form answers for it: its re-render shows the saved state.
      if (attCalls[form].isNewest(mineInForm)) {
        attError = errorText(e);
        renderAtt();
      }
      return false;
    }
  }

  /**
   * A command succeeded, but a later-started call was applied first, whose snapshot may predate
   * this write: loads the settings again under a new ticket. A failing reload keeps what the
   * page has. Returns false when the page was disposed meanwhile.
   */
  async function reloadAtt(): Promise<boolean> {
    const mine = attAnswers.start();
    try {
      const fresh = await api.getAttachmentSettings();
      if (disposed) return false;
      if (attAnswers.accept(mine)) att = fresh;
    } catch {
      if (disposed) return false;
    }
    return true;
  }

  function attachmentsSection(a: AttachmentSettings): HTMLElement {
    const sec = section(t('settings.nav_attachments'), 'set-att-title');
    const err = errorLine();
    setError(err, attError);

    const limitForm = el('form', 'settings-form');
    limitForm.noValidate = true;
    const limit = textInput('number');
    limit.min = '1';
    limit.max = '200';
    limit.value = limitDraft ?? String(a.max_mb);
    limit.addEventListener('input', () => { limitDraft = limit.value; });
    limitForm.append(
      field(t('app.att_limit_label'), limit, 'set-att-max'), submitButton(t('common.save')),
      el('p', 'muted', t('app.att_limit_hint')),
    );
    limitForm.addEventListener('submit', (ev) => {
      ev.preventDefault();
      const mb = parseIntInRange(limit.value, 1, 200);
      if (mb === null) {
        captureDrafts();
        attError = t('msg.attachment_mb', { min: 1, max: 200 });
        renderAtt();
        return;
      }
      void runAtt('limit', () => api.setAttachmentMaxMb(mb), () => { limitDraft = null; });
    });

    const dirForm = el('form', 'settings-form');
    dirForm.noValidate = true;
    const dir = textInput();
    dir.value = dirDraft ?? a.save_dir ?? '';
    dir.placeholder = a.default_save_dir;
    dir.addEventListener('input', () => { dirDraft = dir.value; });
    const reset = button(t('app.use_default'));
    reset.addEventListener('click', () => {
      void runAtt('dir', () => api.setAttachmentSaveDir(null), () => { dirDraft = null; });
    });
    const dirActions = el('div', 'actions');
    dirActions.append(submitButton(t('common.save')), reset);
    dirForm.append(field(t('app.att_dir_label'), dir, 'set-att-dir'), dirActions);
    dirForm.addEventListener('submit', (ev) => {
      ev.preventDefault();
      const value = dir.value.trim();
      void runAtt('dir', () => api.setAttachmentSaveDir(value === '' ? null : value), () => { dirDraft = null; });
    });

    const cache = el('div', 'attachment-cache');
    cache.append(el('p', undefined, t('app.cache_usage', { used: formatBytes(a.cache_bytes), limit: formatBytes(a.cache_limit_bytes) })));
    if (confirmClear) {
      const box = el('div', 'confirm');
      box.setAttribute('role', 'group');
      box.setAttribute('aria-label', t('app.clear_cache'));
      const yes = button(t('app.clear'), 'primary');
      const no = button(t('common.cancel'));
      yes.addEventListener('click', () => {
        yes.disabled = true;
        void runAtt('cache', () => api.clearAttachmentCache(), () => { confirmClear = false; }).then((ok) => {
          if (!ok) {
            confirmClear = false;
            renderAtt();
          }
        });
      });
      no.addEventListener('click', () => {
        confirmClear = false;
        renderAtt();
      });
      const actions = el('div', 'actions');
      actions.append(yes, no);
      box.append(
        el('p', undefined, t('app.clear_confirm')),
        actions,
      );
      cache.append(box);
    } else {
      const clear = button(t('app.clear_cache'));
      clear.addEventListener('click', () => {
        captureDrafts();
        attError = null;
        confirmClear = true;
        renderAtt();
      });
      cache.append(clear);
    }
    sec.append(limitForm, dirForm, cache, err);
    return sec;
  }

  function renderAtt(): void {
    if (!att) return;
    const sec = attachmentsSection(att);
    keepFocus(attRoot, () => { attRoot.replaceChildren(sec); return attRoot; });
  }

  async function loadAtt(): Promise<void> {
    const mine = attAnswers.start();
    try {
      const fresh = await api.getAttachmentSettings();
      if (disposed) return;
      if (attAnswers.accept(mine)) att = fresh;
      renderAtt();
    } catch (e) {
      if (!disposed) setError(attLoadError, errorText(e));
    }
  }
  void loadAtt();
  return { root, dispose() { disposed = true; } };
}

/** Anweisungen für Agents: loads on its own when created and does not depend on an account. */
export function createInstructionsSettings(): SettingsPage {
  let disposed = false;
  const insRoot = el('div', 'settings');
  const insLoadError = errorLine();
  const root = el('div', 'settings');
  root.append(insLoadError, insRoot);

  let ins: InstructionsSettings | null = null;
  let insError: string | null = null;
  const insAnswers = latestAnswer();
  /** Only saves start here: a load never hides the error of a save. */
  const insCalls = latestAnswer();
  /** Unsaved text; `null` shows the saved value. */
  let insDraft: string | null = null;

  /**
   * Saves the general text. On success the draft is dropped only when the text is still what
   * was submitted, so typing done while the save was in flight is kept.
   */
  async function runIns(call: () => Promise<InstructionsSettings>, submitted: string): Promise<boolean> {
    insError = null;
    const mine = insAnswers.start();
    const mineSave = insCalls.start();
    try {
      const fresh = await call();
      if (disposed) return false;
      if (insAnswers.accept(mine)) ins = fresh;
      else if (!(await reloadIns())) return false;
      if (insDraft === submitted) insDraft = null;
      renderIns();
      return true;
    } catch (e) {
      if (disposed) return false;
      // A newer save of the same text answers for it.
      if (insCalls.isNewest(mineSave)) {
        insError = errorText(e);
        renderIns();
      }
      return false;
    }
  }

  /** As `reloadAtt`: reloads after a successful save whose answer was overtaken. */
  async function reloadIns(): Promise<boolean> {
    const mine = insAnswers.start();
    try {
      const fresh = await api.getInstructionsSettings();
      if (disposed) return false;
      if (insAnswers.accept(mine)) ins = fresh;
    } catch {
      if (disposed) return false;
    }
    return true;
  }

  function instructionsAppSection(i: InstructionsSettings): HTMLElement {
    const sec = section(t('settings.nav_instructions'), 'set-ins-title');
    const err = errorLine();
    setError(err, insError);
    const form = el('form', 'settings-form');
    form.noValidate = true;
    form.append(
      countedTextArea(insDraft ?? i.general ?? '', 'set-ins-general', t('app.instructions_general'), (v) => { insDraft = v; }),
      submitButton(t('common.save')),
      el('p', 'muted', t('app.instructions_hint')),
    );
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      const area = form.querySelector<HTMLTextAreaElement>('#set-ins-general')!;
      insDraft = area.value;
      const value = area.value.trim();
      void runIns(() => api.setGeneralInstructions(value === '' ? null : value), area.value);
    });
    sec.append(form, err);
    return sec;
  }

  function renderIns(): void {
    if (!ins) return;
    const sec = instructionsAppSection(ins);
    keepFocus(insRoot, () => { insRoot.replaceChildren(sec); return insRoot; });
  }

  async function loadIns(): Promise<void> {
    const mine = insAnswers.start();
    try {
      const fresh = await api.getInstructionsSettings();
      if (disposed) return;
      if (insAnswers.accept(mine)) ins = fresh;
      renderIns();
    } catch (e) {
      if (!disposed) setError(insLoadError, errorText(e));
    }
  }
  void loadIns();
  return { root, dispose() { disposed = true; } };
}
