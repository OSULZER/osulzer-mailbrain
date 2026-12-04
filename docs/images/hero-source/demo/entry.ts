// Demo entry: picks a view with `?view=`, starts the real app (ui/src/main.ts) against the fakes
// and clicks through to that view. Only for the screenshots; nothing in ui/src imports this.
// Button texts come from the UI's own dictionaries, so the clicks work in either language (`?lang=`).
import { t } from '../../../../ui/src/i18n';

type DemoView = string;

const params = new URLSearchParams(location.search);
const view = (params.get('view') ?? 'overview') as DemoView;

/** Resolves with the first element matching `selector` (polled, so it works under virtual time). */
function waitFor<T extends Element>(selector: string, timeoutMs = 2500): Promise<T> {
  return new Promise((resolve, reject) => {
    const started = Date.now();
    const tick = (): void => {
      const found = document.querySelector<T>(selector);
      if (found) resolve(found);
      else if (Date.now() - started > timeoutMs) reject(new Error(`[demo] ${selector} did not appear`));
      else setTimeout(tick, 20);
    };
    tick();
  });
}

const click = async (selector: string): Promise<void> => (await waitFor<HTMLElement>(selector)).click();

/** Marks the page as finished for shoot.mjs; a failure is shown big, so a broken shot is noticed. */
function done(error?: unknown): void {
  if (error) {
    console.error(error);
    const p = document.createElement('p');
    p.textContent = `DEMO FAILED: ${String(error)}`;
    p.style.cssText = 'position:fixed;inset:0;background:red;color:white;font-size:40px;z-index:9999';
    document.body.append(p);
  }
  document.documentElement.dataset.demoReady = 'true';
}

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

/** Clicks the button whose text is `text` (the wizard's buttons have no ids). */
async function clickText(text: string): Promise<void> {
  const deadline = Date.now() + 2500;
  for (;;) {
    const found = [...document.querySelectorAll<HTMLElement>('button')].find((b) => b.textContent === text && !(b as HTMLButtonElement).disabled);
    if (found) return found.click();
    if (Date.now() > deadline) throw new Error(`[demo] button "${text}" did not appear`);
    await sleep(20);
  }
}

function setValue(selector: string, value: string): void {
  const input = document.querySelector<HTMLInputElement>(selector)!;
  input.value = value;
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

/** The first-start wizard up to `step` (needs `?accounts=0`, which shoot.mjs adds for wizard-* views). */
async function wizard(step: string): Promise<void> {
  await waitFor('.wizard-card');
  if (step === 'language') return;
  await clickText(t('wizard.next'));
  if (step === 'provider') return;
  await click('.wizard-tile[data-provider="gmail"]');
  await clickText(t('wizard.next'));
  await waitFor('#wizard-address');
  if (step === 'signin') return;
  setValue('#wizard-address', 'office@musterfirma.example.com');
  setValue('input[type="password"]', 'demo-only');
  await clickText(t('wizard.test'));
  await waitFor('.wizard-alert.ok:not([hidden])');
  if (step === 'signin-ok') return;
  await clickText(t('wizard.next'));
  await waitFor('.wizard-index');
  if (step === 'index') return;
  await clickText(t('wizard.next'));
  await waitFor('.wizard-agent');
}

async function drive(): Promise<void> {
  switch (view) {
    case 'overview':
      await waitFor('.home-accounts .card');
      break;
    case 'details':
      // The collapsible sync and index details of the overview, with the remove dialog open.
      (await waitFor<HTMLDetailsElement>('.home-details')).open = true;
      await waitFor('.home-status progress, .home-status wa-progress-bar');
      document.querySelector<HTMLElement>('.home-status .actions button.danger')?.click();
      await sleep(400);
      break;
    case 'activity':
      // The newest entry is the reply draft to the quote request; its mail opens above the log.
      await click('#nav-activity');
      await click('.entries .entry-open');
      await waitFor('.mail-panel .mail-text');
      break;
    case 'activity-write':
      // Only the writing actions: several agent actions with their "Undo" buttons in the frame.
      await click('#nav-activity');
      await waitFor('.entries .entry-open');
      await clickText(t('activity.kind_write'));
      await sleep(300);
      break;
    case 'agents': {
      await click('#nav-agents');
      const input = await waitFor<HTMLInputElement>('#agent-name');
      input.value = 'Cursor';
      // The new agent may read the first mailbox, so its key panel shows no "sees no mailbox" note.
      const first = document.querySelector<HTMLSelectElement>('form.add-agent select')!;
      first.value = '1';
      input.form!.requestSubmit();
      await waitFor('.token-panel .snippet');
      await waitFor('.clients .client + .client');
      // Scroll so the new key and its setup (command, JSON) are in the frame, not cut through a button.
      document.querySelector('.token-panel')!.scrollIntoView({ block: 'start' });
      window.scrollBy(0, -12);
      await sleep(200);
      break;
    }
    case 'agents-empty':
      await click('#nav-agents');
      await waitFor('#agent-name');
      break;
    case 'style':
      await click('#nav-settings');
      await click('#set-nav-1-style');
      await waitFor('#set-style-formal');
      break;
    case 'startup':
      await click('#nav-settings');
      await click('#set-nav-startup');
      await waitFor('#set-autostart');
      break;
    case 'add-account':
      await click('#nav-settings');
      await click('#set-nav-accounts');
      await clickText(t('accounts.add'));
      await waitFor('.add-account-dialog');
      await sleep(400);
      break;
    default:
      if (view.startsWith('settings-')) {
        // `settings-<id of the nav entry after "set-nav-">`, e.g. settings-llm or settings-1-rights.
        await click('#nav-settings');
        await click(`#set-nav-${view.slice('settings-'.length)}`);
        await sleep(300);
      } else if (view.startsWith('wizard-')) {
        await wizard(view.slice('wizard-'.length));
      } else if (view !== 'update' && view !== 'dev') {
        throw new Error(`[demo] unknown view "${view}"`);
      } else {
        await waitFor('.update-banner, .dev-banner');
      }
  }
}

await import('../../../../ui/src/main');
drive().then(() => done(), done);

// A module (top-level await above).
export {};
