// Demo entry: picks a view with `?view=`, starts the real app (ui/src/main.ts) against the fakes
// and clicks through to that view. Only for the screenshots; nothing in ui/src imports this.
type DemoView = 'search' | 'agents' | 'style' | 'startup';

const params = new URLSearchParams(location.search);
const view = (params.get('view') ?? 'search') as DemoView;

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

async function drive(): Promise<void> {
  switch (view) {
    case 'search':
      // The newest entry is the reply draft to the quote request; its mail opens above the log.
      await click('.home-activity .entry-open');
      await waitFor('.mail-panel .mail-text');
      break;
    case 'agents': {
      const input = await waitFor<HTMLInputElement>('#agent-name');
      // The address line comes from get_index_status; the stdio hint needs its `stdio_path`.
      await waitFor('.home-agents p:not(:empty)');
      input.value = 'Cursor';
      input.form!.requestSubmit();
      await waitFor('.token-panel .snippet');
      await waitFor('.clients .client + .client');
      // The agents section sits below the status cards; the shot starts at its top.
      window.scrollTo(0, document.querySelector<HTMLElement>('.home-agents')!.getBoundingClientRect().top + window.scrollY - 24);
      break;
    }
    case 'style':
      await click('#open-settings');
      await click('#set-nav-1-style');
      await waitFor('#set-style-formal');
      break;
    case 'startup':
      await click('#open-settings');
      await click('#set-nav-startup');
      await waitFor('#set-autostart:not([disabled])');
      break;
  }
}

await import('../../../../ui/src/main');
drive().then(() => done(), done);

// A module (top-level await above).
export {};
