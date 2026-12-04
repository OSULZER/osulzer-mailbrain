import { api, errorText, type AccountStatus, type UiLanguageSetting } from './api';
import { button, el, errorLine, setError } from './dom';
import { getLanguage, onLanguageChange, setLanguage, t } from './i18n';
import type { Key } from './i18n/de';
import { createAgentStep } from './wizard/agent-step';
import { createConnectFlow } from './wizard/connect';
import { createIndexStep } from './wizard/index-step';

type StepId = 'welcome' | 'provider' | 'signin' | 'index' | 'agent';

const STEPS: Array<{ id: StepId; label: Key }> = [
  { id: 'welcome', label: 'wizard.step_welcome' },
  { id: 'provider', label: 'wizard.step_provider' },
  { id: 'signin', label: 'wizard.step_signin' },
  { id: 'index', label: 'wizard.step_index' },
  { id: 'agent', label: 'wizard.step_agent' },
];

function stepper(current: StepId): HTMLElement {
  const list = el('ol', 'wizard-steps');
  list.setAttribute('aria-label', t('wizard.steps_aria'));
  const at = STEPS.findIndex((s) => s.id === current);
  STEPS.forEach((s, i) => {
    const li = el('li', i < at ? 'done' : i === at ? 'cur' : '');
    if (i === at) li.setAttribute('aria-current', 'step');
    li.append(el('span', 'n', i < at ? '✓' : String(i + 1)), el('span', undefined, t(s.label)));
    list.append(li);
  });
  return list;
}

function brand(): HTMLElement {
  const b = el('div', 'wizard-brand');
  const logo = el('span', 'brand-logo');
  logo.setAttribute('aria-hidden', 'true');
  b.append(logo, el('span', undefined, 'OSULZER Mailbrain'));
  return b;
}

/** The language choice of step 1; the choice is saved and the wizard redraws in that language. */
function languageChoice(): HTMLElement {
  const box = el('div', 'wizard-lang');
  box.setAttribute('role', 'group');
  box.setAttribute('aria-label', t('wizard.language'));
  const error = errorLine();
  for (const lang of ['de', 'en'] as const) {
    const b = button(t(lang === 'de' ? 'lang.de' : 'lang.en'), 'wizard-tile');
    b.dataset.lang = lang;
    b.setAttribute('aria-pressed', String(getLanguage() === lang));
    b.addEventListener('click', () => {
      setError(error, null);
      api.setUiLanguage(lang as UiLanguageSetting).then(
        (info) => setLanguage(info.effective),
        (e: unknown) => setError(error, errorText(e)),
      );
    });
    box.append(b);
  }
  const wrap = el('div');
  wrap.append(box, error);
  return wrap;
}

/**
 * The first-start wizard: welcome and language, provider, sign in, indexing, agent. It is shown
 * while there is no account; nothing is saved before "Next" on the sign-in step. `onDone` runs
 * when the last step is finished or skipped. The returned function removes the wizard.
 */
export function mountWizard(root: HTMLElement, onDone: () => void): () => void {
  const flow = createConnectFlow();
  let step: StepId = 'welcome';
  let finished = false;
  let disposed = false;
  let stepDispose: (() => void) | null = null;
  /** The mailbox added on the sign-in step; the agent step preselects it. */
  let connected: AccountStatus | null = null;

  function finish(): void {
    if (finished || disposed) return;
    finished = true;
    onDone();
  }

  function draw(): void {
    stepDispose?.();
    stepDispose = null;
    const card = el('section', 'wizard-card');
    const title = el('h2');
    const foot = el('div', 'wizard-foot');
    const actions = el('div', 'wizard-foot-actions');
    foot.append(actions);
    const next = button(t('wizard.next'), 'primary');
    const back = button(t('wizard.back'));
    let body: HTMLElement;
    let nextAction: () => void = () => {};

    switch (step) {
      case 'welcome': {
        title.textContent = t('wizard.welcome_title');
        body = el('div');
        body.append(el('p', 'wizard-sub', t('wizard.welcome_text')), languageChoice());
        nextAction = () => go('provider');
        actions.append(next);
        break;
      }
      case 'provider': {
        title.textContent = t('wizard.provider_title');
        body = el('div');
        const update = (): void => { next.disabled = flow.provider() === null; };
        body.append(el('p', 'wizard-sub', t('wizard.provider_sub')), flow.providerView(update));
        update();
        back.addEventListener('click', () => go('welcome'));
        nextAction = () => go('signin');
        actions.append(back, next);
        break;
      }
      case 'signin': {
        let adding = false;
        const update = (): void => {
          next.disabled = adding || !flow.canAdd();
          back.disabled = adding;
        };
        const view = flow.signInView(update);
        title.textContent = view.title;
        body = el('div');
        body.append(el('p', 'wizard-sub', t('wizard.signin_sub')), view.root);
        update();
        back.addEventListener('click', () => go('provider'));
        nextAction = () => {
          if (adding || !flow.canAdd()) return;
          adding = true;
          next.textContent = t('wizard.adding');
          update();
          void flow.add().then((account: AccountStatus | null) => {
            adding = false;
            next.textContent = t('wizard.next');
            if (disposed) return;
            if (account) {
              connected = account;
              go('index');
            }
            else update();
          });
        };
        actions.append(back, next);
        break;
      }
      case 'index': {
        title.textContent = t('wizard.index_title');
        const index = createIndexStep();
        stepDispose = index.dispose;
        body = index.root;
        nextAction = () => go('agent');
        actions.append(next);
        break;
      }
      case 'agent': {
        const agent = createAgentStep(finish, connected);
        const heading = el('span', 'wizard-optional', t('wizard.agent_optional'));
        title.append(t('wizard.agent_title'), ' ', heading);
        stepDispose = agent.dispose;
        body = agent.root;
        actions.append(agent.footer);
        break;
      }
    }
    next.addEventListener('click', () => nextAction());
    card.append(title, body, foot);
    const page = el('div', 'wizard');
    page.append(brand(), stepper(step), card);
    root.replaceChildren(page);
  }

  function go(next: StepId): void {
    if (disposed) return;
    step = next;
    draw();
  }

  // Only the language step changes the language; the typed sign-in values are not kept over it.
  const offLanguage = onLanguageChange(() => {
    if (disposed) return;
    flow.discard();
    draw();
  });
  draw();

  return () => {
    if (disposed) return;
    disposed = true;
    offLanguage();
    stepDispose?.();
    stepDispose = null;
    flow.discard();
    root.replaceChildren();
  };
}

/**
 * Settings → Manage accounts → Add account: steps 2 and 3 of the wizard in a dialog with
 * "Cancel". Nothing is saved before the account is added; `onAdded` gets the new account.
 */
export function openAddAccountDialog(onAdded: (account: AccountStatus) => void): void {
  const flow = createConnectFlow();
  let step: 'provider' | 'signin' = 'provider';
  const dialog = el('wa-dialog', 'add-account-dialog');
  dialog.setAttribute('label', t('wizard.dialog_title'));
  dialog.setAttribute('open', '');

  // While the account is being added nothing may close the dialog: the add would still finish.
  let adding = false;
  const close = (): void => {
    flow.discard();
    dialog.remove();
    offLanguage();
  };
  dialog.addEventListener('wa-hide', (ev) => {
    if (adding && ev.target === dialog) ev.preventDefault();
  });
  // The dialog's own close button and Escape.
  dialog.addEventListener('wa-after-hide', (ev) => {
    if (ev.target === dialog) close();
  });
  const offLanguage = onLanguageChange(() => {
    if (!adding) close();
  });

  function draw(): void {
    const body = el('div');
    const footer = el('div', 'wizard-foot-actions');
    footer.slot = 'footer';
    const cancel = button(t('common.cancel'));
    cancel.addEventListener('click', close);
    const next = button(t(step === 'provider' ? 'wizard.next' : 'accounts.add'), 'primary');
    const back = button(t('wizard.back'));
    if (step === 'provider') {
      const update = (): void => { next.disabled = flow.provider() === null; };
      body.append(el('h3', undefined, t('wizard.provider_title')), flow.providerView(update));
      update();
      next.addEventListener('click', () => {
        step = 'signin';
        draw();
      });
      footer.append(cancel, next);
    } else {
      const update = (): void => {
        next.disabled = adding || !flow.canAdd();
        cancel.disabled = adding;
        back.disabled = adding;
      };
      const view = flow.signInView(update);
      body.append(el('h3', undefined, view.title), view.root);
      update();
      back.addEventListener('click', () => {
        step = 'provider';
        draw();
      });
      next.addEventListener('click', () => {
        if (adding || !flow.canAdd()) return;
        adding = true;
        next.textContent = t('wizard.adding');
        update();
        void flow.add().then((account) => {
          adding = false;
          next.textContent = t('accounts.add');
          if (account) {
            close();
            onAdded(account);
          } else update();
        });
      });
      footer.append(cancel, back, next);
    }
    dialog.replaceChildren(body, footer);
  }
  draw();
  document.body.append(dialog);
}
