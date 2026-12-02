import {
  api, errorText, type JobView, type StyleGenerator, type StyleGuide, type StyleRegister, type StyleSettings,
} from '../api';
import { button, el, errorLine, keepFocus, setError, subscribe } from '../dom';
import { mailCount } from '../format';
import { locale, messageText, t } from '../i18n';
import { latestAnswer } from '../latest';
import { countedTextArea, section } from './controls';

export const STYLE_MAX = 10000;

const REGISTERS: StyleRegister[] = ['formal', 'personal'];

/** The heading of a register's guide. */
const registerTitle = (id: StyleRegister): string => t(id === 'formal' ? 'style.formal' : 'style.personal');

const dateFormat = () => new Intl.DateTimeFormat(locale(), { day: '2-digit', month: '2-digit', year: 'numeric' });

/** `m:ss` since `startedMs`. */
export function elapsedText(startedMs: number, nowMs: number): string {
  const s = Math.max(0, Math.floor((nowMs - startedMs) / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

/** The status line of a running job, without the elapsed time. */
export function progressText(job: JobView): string {
  const p = job.progress;
  if (!p) return t('style.running');
  switch (p.phase) {
    case 'queued':
      return t('style.queued');
    case 'collecting':
      return t('style.collecting');
    case 'reading':
      return t('style.reading', { mails: mailCount(p.mails), chars: p.chars });
    case 'writing':
      return p.answer_chars > 0
        ? t('style.writing', { chars: p.answer_chars })
        : t('style.thinking', { chars: p.thinking_chars });
  }
}

/** The settings without the progress of running jobs: what decides a full redraw. */
function withoutProgress(s: StyleSettings | null): string {
  return JSON.stringify(s && { ...s, jobs: s.jobs.map((j) => ({ ...j, progress: null })) });
}

/** „erzeugt 24.11.2026 · 38 Mails · model“, „von dir bearbeitet · n Mails“ or „noch nicht erzeugt“. */
function metaText(g: StyleGuide | undefined): string {
  if (!g) return t('style.not_generated');
  const count = g.sample_count === null ? [] : [mailCount(g.sample_count)];
  if (g.edited_by_user) return [t('style.edited_by_you'), ...count].join(' · ');
  const when = g.generated_at === null ? t('style.generated') : t('style.generated_on', { date: dateFormat().format(new Date(g.generated_at * 1000)) });
  return [when, ...count, ...(g.model ? [g.model] : [])].join(' · ');
}

/**
 * The „Schreibstil“ page of an account: who writes the guides, and the two guides with their
 * generation state. Returns the dispose function; late answers after it are dropped.
 */
export function mountStyleSettings(
  root: HTMLElement, account: { id: number; address: string }, openLlm: () => void = () => {},
): () => void {
  const accountId = account.id;
  let disposed = false;
  let settings: StyleSettings | null = null;
  let error: string | null = null;
  // The newest applied answer wins, of loads and commands alike.
  const answers = latestAnswer();
  /** Only commands start here: a reload never hides the error of a command. */
  const commands = latestAnswer();
  /** Unsaved text per register; `null` shows the saved text. */
  const drafts: Record<StyleRegister, string | null> = { formal: null, personal: null };
  /** The register whose „Neu erzeugen“ waits for the confirmation. */
  let confirming: StyleRegister | null = null;
  /** The copy box with the agent prompt is open. */
  let promptOpen = false;
  let copied = false;
  let busy = false;

  const loadError = errorLine();
  const host = el('div');
  root.append(loadError, host);

  // The elapsed time of a running job ticks without asking the backend.
  const ticker = setInterval(() => {
    for (const t of host.querySelectorAll<HTMLElement>('.style-elapsed[data-started]')) {
      t.textContent = elapsedText(Number(t.dataset.started), Date.now());
    }
  }, 1000);

  /** Runs a command whose answer is the fresh settings. Returns whether it succeeded. */
  async function run(call: () => Promise<StyleSettings>, after?: () => void): Promise<boolean> {
    captureDrafts();
    error = null;
    const mine = answers.start();
    const command = commands.start();
    busy = true;
    try {
      const fresh = await call();
      if (disposed) return false;
      if (answers.accept(mine)) settings = fresh;
      after?.();
      return true;
    } catch (e) {
      // A newer command cleared the line and answers for the page now.
      if (!disposed && commands.isNewest(command)) error = errorText(e);
      return false;
    } finally {
      if (!disposed) {
        busy = false;
        render();
      }
    }
  }

  function captureDrafts(): void {
    for (const r of REGISTERS) {
      const area = host.querySelector<HTMLTextAreaElement>(`#set-style-${r}`);
      // Only text that differs from the saved text is a draft; the rest follows the saved guide.
      if (area) drafts[r] = area.value !== (guideOf(r)?.text ?? '') ? area.value : null;
    }
  }

  /** Forgets the typed text of a register, so a regenerated guide shows up. */
  function discardDraft(reg: StyleRegister): void {
    drafts[reg] = null;
    const area = host.querySelector<HTMLTextAreaElement>(`#set-style-${reg}`);
    if (area) area.value = guideOf(reg)?.text ?? '';
  }

  function guideOf(reg: StyleRegister): StyleGuide | undefined {
    return settings?.guides.find((g) => g.register === reg);
  }

  async function generate(regs: StyleRegister[]): Promise<void> {
    if (!settings) return;
    confirming = null;
    const edited = regs.filter((r) => guideOf(r)?.edited_by_user);
    if (settings.generator === 'endpoint') {
      // The job carries the confirmed overwrite: the edit mark goes only with a saved new
      // guide, and an edit saved while the guide is being generated wins. The typed text
      // goes once the job has started.
      await run(() => api.generateStyleGuides(accountId, regs, edited.length > 0), () => {
        for (const r of regs) discardDraft(r);
      });
      return;
    }
    // Agent mode: no job carries the permission, so the confirmed overwrite lifts the edit
    // mark first, then the user tells their agent.
    for (const r of regs) discardDraft(r);
    for (const r of edited) {
      const ok = await run(() => api.resetStyleGuideEdit(accountId, r));
      if (!ok || disposed) return;
    }
    copied = false;
    promptOpen = true;
    render();
  }

  function generatorSection(s: StyleSettings): HTMLElement {
    const box = el('fieldset', 'style-generator');
    box.append(el('legend', undefined, t('style.generated_via')));
    const options: [StyleGenerator, string][] = [['endpoint', t('style.via_endpoint')], ['agent', t('style.via_agent')]];
    for (const [value, text] of options) {
      const label = el('label', 'style-radio');
      const radio = el('input');
      radio.type = 'radio';
      radio.name = 'style-generator';
      radio.value = value;
      radio.checked = s.generator === value;
      radio.addEventListener('change', () => {
        promptOpen = false;
        confirming = null;
        void run(() => api.setStyleGenerator(accountId, value));
      });
      label.append(radio, ` ${text}`);
      box.append(label);
    }
    return box;
  }

  function promptBox(): HTMLElement {
    const box = el('div', 'confirm');
    box.append(el('p', undefined, t('style.tell_agent')));
    const prompt = t('style.agent_prompt', { address: account.address });
    const text = el('p', 'style-prompt', prompt);
    text.id = 'set-style-prompt';
    const copy = button(copied ? t('style.copied') : t('agents.copy'));
    copy.addEventListener('click', () => {
      captureDrafts();
      const done = (): Promise<void> => {
        try {
          return navigator.clipboard.writeText(prompt);
        } catch (e) {
          return Promise.reject(e);
        }
      };
      done().then(
        () => {
          copied = true;
          if (!disposed) render();
        },
        () => {
          error = t('style.copy_failed');
          if (!disposed) render();
        },
      );
    });
    box.append(text, copy);
    return box;
  }

  function registerSection(s: StyleSettings, reg: StyleRegister, single: boolean): HTMLElement {
    const g = guideOf(reg);
    const title = registerTitle(reg);
    const wrap = el('div', 'style-register');
    const head = el('div', 'style-head');
    head.append(el('h3', undefined, title), el('span', 'muted style-meta', metaText(g)));
    wrap.append(head);

    const job = s.jobs.find((j) => j.register === reg);
    const running = job?.state === 'running';
    if (job) wrap.append(jobBox(job));

    const area = countedTextArea(drafts[reg] ?? g?.text ?? '', `set-style-${reg}`, t('style.guide_aria', { title }), (v) => {
      drafts[reg] = v;
    }, STYLE_MAX);
    wrap.append(area);

    const actions = el('div', 'actions');
    const save = button(t('common.save'), 'primary');
    save.disabled = busy;
    save.addEventListener('click', () => {
      const value = host.querySelector<HTMLTextAreaElement>(`#set-style-${reg}`)!.value;
      drafts[reg] = value;
      void run(() => api.saveStyleGuideText(accountId, reg, value), () => {
        if (drafts[reg] === value) drafts[reg] = null;
      });
    });
    actions.append(save);
    if (!single) {
      const regen = button(t('style.regenerate'));
      regen.disabled = busy || running || (s.generator === 'endpoint' && !s.endpoint_ready);
      regen.addEventListener('click', () => {
        captureDrafts();
        if (g?.edited_by_user) {
          confirming = reg;
          error = null;
          render();
        } else {
          void generate([reg]);
        }
      });
      actions.append(regen);
    }
    wrap.append(actions);

    if (confirming === reg) {
      const box = el('div', 'confirm');
      box.setAttribute('role', 'group');
      box.setAttribute('aria-label', t('style.regenerate_aria', { title }));
      const yes = button(t('style.yes'), 'primary');
      const no = button(t('common.cancel'));
      yes.addEventListener('click', () => void generate([reg]));
      no.addEventListener('click', () => {
        confirming = null;
        render();
      });
      const row = el('div', 'actions');
      row.append(yes, no);
      box.append(el('p', undefined, t(reg === 'formal' ? 'style.confirm_formal' : 'style.confirm_personal')), row);
      wrap.append(box);
    }
    return wrap;
  }

  /** The state line of a job; a running one gets a moving bar and the elapsed time. */
  function jobBox(job: JobView): HTMLElement {
    const box = el('div', 'style-job');
    box.dataset.register = job.register;
    if (job.state !== 'running') {
      const msg = job.message ? messageText(job.message) : null;
      const text = job.state === 'error' ? t('style.job_error', { text: msg ?? t('style.unknown') }) : (msg ?? t('style.done'));
      box.append(el('p', job.state === 'error' ? 'error' : 'muted', text));
      return box;
    }
    box.setAttribute('role', 'status');
    const line = el('p', 'muted style-job-line', progressText(job));
    const started = job.progress?.started_ms ?? null;
    if (started !== null) {
      const time = el('span', 'style-elapsed', elapsedText(started, Date.now()));
      time.dataset.started = String(started);
      line.append(' · ', time);
    }
    // The length of a model run is not known in advance: an indeterminate bar.
    const bar = el('wa-progress-bar');
    bar.setAttribute('indeterminate', '');
    bar.setAttribute('label', progressText(job));
    box.append(line, bar);
    if (job.progress?.phase === 'reading') {
      box.append(el('p', 'muted style-job-hint', t('style.reading_hint')));
    }
    return box;
  }

  /** Swaps only the job lines, so typing in a guide is not disturbed by progress updates. */
  function patchJobs(): void {
    for (const job of settings?.jobs ?? []) {
      host.querySelector(`.style-job[data-register="${job.register}"]`)?.replaceWith(jobBox(job));
    }
  }

  function render(): void {
    if (!settings) return;
    const s = settings;
    const sec = section(t('account.page_style'), 'set-style-title');
    sec.append(generatorSection(s));

    const blocked = s.generator === 'endpoint' && !s.endpoint_ready;
    if (blocked) {
      const note = el('p', 'muted');
      note.append(`${t('style.set_up_first')} `);
      const open = button(t('style.go_to_llm'));
      open.id = 'set-style-open-llm';
      open.addEventListener('click', openLlm);
      note.append(open);
      sec.append(note);
    }

    const none = REGISTERS.every((r) => !guideOf(r));
    for (const r of REGISTERS) sec.append(registerSection(s, r, none));
    if (none) {
      const both = button(t('style.generate_both'), 'primary');
      both.disabled = busy || blocked || s.jobs.some((j) => j.state === 'running');
      both.addEventListener('click', () => {
        captureDrafts();
        void generate(['formal', 'personal']);
      });
      const row = el('div', 'actions');
      row.append(both);
      sec.append(row);
    }
    if (promptOpen && s.generator === 'agent') sec.append(promptBox());

    const err = errorLine();
    setError(err, error);
    sec.append(err);
    keepFocus(host, () => { host.replaceChildren(sec); return host; });
  }

  async function load(): Promise<void> {
    const mine = answers.start();
    try {
      const fresh = await api.getStyleSettings(accountId);
      if (disposed) return;
      setError(loadError, null);
      if (!answers.accept(mine)) return;
      // `style-changed` comes with every progress step: unchanged settings leave the page (and
      // the caret in a textarea) alone.
      if (JSON.stringify(fresh) === JSON.stringify(settings)) return;
      if (withoutProgress(fresh) === withoutProgress(settings)) {
        settings = fresh;
        patchJobs();
        return;
      }
      captureDrafts();
      settings = fresh;
      render();
    } catch (e) {
      if (!disposed) setError(loadError, errorText(e));
    }
  }

  // Generation jobs, their progress and a guide saved by an agent all arrive as `style-changed`.
  const unsubscribe = subscribe(api.onStyleChanged((id) => {
    if (id === accountId) void load();
  }));
  void load();

  return () => {
    disposed = true;
    clearInterval(ticker);
    unsubscribe();
    root.replaceChildren();
  };
}
