import { api, errorText, type AccountSettings } from '../api';
import { errorLine, keepFocus, setError } from '../dom';
import { t } from '../i18n';
import { latestAnswer, type LatestAnswer } from '../latest';
import { createConnectionSections } from './account-connection';
import type { AccountContext, RunOptions, SectionBuilder } from './account-context';
import { createFoldersSection } from './account-folders';
import { createInstructionsSection } from './account-instructions';
import { createAgentKeywordSection, createKeywordSection } from './account-keyword';
import { createRightsSections } from './account-rights';
import { createSignaturesSection } from './account-signatures';

export type AccountSectionKey = 'level' | 'sender' | 'smtp' | 'folders' | 'signatures' | 'recipients' | 'instructions' | 'keyword' | 'agent_keyword';
type Key = AccountSectionKey;
type FormControl = HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement;

const KEYS: Key[] = ['level', 'sender', 'smtp', 'folders', 'signatures', 'recipients', 'instructions', 'keyword', 'agent_keyword'];
export interface AccountPage {
  id: 'connection' | 'rights' | 'signatures' | 'folders' | 'instructions' | 'style' | 'keyword' | 'spam';
  /** The menu and title text, in the current language. */
  label(): string;
  sections: AccountSectionKey[];
}

export const ACCOUNT_PAGES: AccountPage[] = [
  { id: 'connection', label: () => t('account.page_connection'), sections: ['sender', 'smtp'] },
  { id: 'rights', label: () => t('account.page_rights'), sections: ['level', 'recipients'] },
  { id: 'signatures', label: () => t('account.page_signatures'), sections: ['signatures'] },
  { id: 'folders', label: () => t('account.page_folders'), sections: ['folders'] },
  { id: 'instructions', label: () => t('account.page_instructions'), sections: ['instructions'] },
  { id: 'style', label: () => t('account.page_style'), sections: [] },
  { id: 'keyword', label: () => t('account.page_keyword'), sections: ['keyword', 'agent_keyword'] },
  // Its own mount (settings/account-spam.ts), like the style page.
  { id: 'spam', label: () => t('account.page_spam'), sections: [] },
];

const SLICES: Record<Key, (s: AccountSettings) => unknown> = {
  // The agent levels are not part of the settings; the section loads and saves them itself.
  level: () => null,
  sender: (s) => s.display_name,
  smtp: (s) => s.smtp,
  folders: (s) => [s.folder_roles, s.folders],
  signatures: (s) => s.signatures,
  recipients: (s) => s.allowed_recipients,
  instructions: (s) => s.instructions,
  keyword: (s) => s.processed_keyword,
  agent_keyword: (s) => s.agent_keyword,
};

/** The account whose settings are shown. */
export interface SettingsAccount {
  id: number;
  address: string;
}

/**
 * The settings of one account: agent levels, sender name, SMTP, folders, signatures, allowed
 * recipients, instructions, the processed keyword and the keyword for agent mail. Every command answers with the fresh
 * settings, which are rendered again. Signature text and HTML are only shown in the edit form.
 * The sections are built by one module per account page (`account-*.ts`), which owns its view state.
 *
 * Everything here belongs to this one account: switching accounts disposes this mount, so a late
 * answer, an open confirmation or a draft of the old account can never show up in or be saved
 * into another account. Returns the dispose function.
 */
export function mountAccountSettings(
  root: HTMLElement, account: SettingsAccount, only?: AccountSectionKey[],
): () => void {
  const keys: Key[] = only ?? KEYS;
  let disposed = false;
  const accountId = account.id;
  const accountAddress = account.address;
  let settings: AccountSettings | null = null;

  const loadError = errorLine();
  root.append(loadError);

  const sections = new Map<Key, HTMLElement>();
  /** What each section showed when it was last built; changed slices are rebuilt after a call. */
  const rendered = new Map<Key, string>();
  // A successful answer is applied unless a newer one was applied already.
  const answers = latestAnswer();
  /** Per section: whether a newer call of the same section started, which decides about an error. */
  const sectionCalls = Object.fromEntries(KEYS.map((k) => [k, latestAnswer()])) as Record<Key, LatestAnswer>;
  /** The error shown in each section; it survives a re-render of the section. */
  const sectionErrors = new Map<Key, string | null>();
  /** The error line of each section as last built, which shows `sectionErrors`. */
  const errorLines = new Map<Key, HTMLElement>();

  /** What the error line of a section shows; the signatures section also shows a failed search. */
  function shownError(key: Key): string | null {
    return sectionErrors.get(key) ?? (key === 'signatures' ? signatures.candidateError() : null);
  }

  /** A new error line for a section builder, showing the section's error. */
  function sectionError(key: Key): HTMLElement {
    const line = errorLine();
    setError(line, shownError(key));
    errorLines.set(key, line);
    return line;
  }

  /** Sets the error of a section and shows it in the section's live line. */
  function setSectionError(key: Key, text: string | null): void {
    sectionErrors.set(key, text);
    const line = errorLines.get(key);
    if (line) setError(line, shownError(key));
  }

  /**
   * Runs a command; on success re-renders the affected sections from the answer (or, when a
   * later-started call was applied first, from a reload), on failure shows the error in the
   * section of `key`. `keep: false` drops the draft input of the own
   * section (used after a form was saved or another form opens).
   */
  async function run(
    call: () => Promise<AccountSettings>, key: Key,
    opts: RunOptions = {},
  ): Promise<boolean> {
    setSectionError(key, null);
    const mine = answers.start();
    const mineInSection = sectionCalls[key].start();
    try {
      const fresh = await call();
      if (disposed) return false;
      if (answers.accept(mine)) settings = fresh;
      else if (!(await reloadAfterOvertaken())) return false;
      opts.after?.();
      for (const k of keys) {
        if (k === key) renderSection(k, opts.keep ?? true);
        else if (settings && rendered.get(k) !== JSON.stringify(SLICES[k](settings))) renderSection(k);
      }
      return true;
    } catch (e) {
      if (disposed) return false;
      // A newer call of this section answers for it: its re-render shows the saved state.
      if (sectionCalls[key].isNewest(mineInSection)) setSectionError(key, errorText(e));
      return false;
    }
  }

  /**
   * A command succeeded, but a later-started call was applied first: its snapshot may predate
   * this command's write. Loads the settings again under a new ticket, so the reload itself
   * never replaces the answer of a call started after it. A failing reload keeps what the page
   * has. Returns false when the view was disposed meanwhile.
   */
  async function reloadAfterOvertaken(): Promise<boolean> {
    const mine = answers.start();
    try {
      const fresh = await api.getAccountSettings(accountId);
      if (disposed) return false;
      if (answers.accept(mine)) settings = fresh;
    } catch {
      if (disposed) return false;
    }
    return true;
  }

  /**
   * Rebuilds one section. Unsaved input of its fields is carried over when `keep` is set, and
   * the focused element (found by its id) keeps the focus.
   */
  function renderSection(key: Key, keep = true): void {
    if (disposed || !settings || !keys.includes(key)) return;
    const old = sections.get(key);
    const fresh = BUILDERS[key](settings);
    rendered.set(key, JSON.stringify(SLICES[key](settings)));
    if (!old) {
      sections.set(key, fresh);
      return;
    }
    if (keep) {
      for (const f of old.querySelectorAll<FormControl>('input[id]:not([type="radio"]), textarea[id], select[id]')) {
        const target = fresh.querySelector<FormControl>(`#${f.id}`);
        if (target) target.value = f.value;
      }
    }
    keepFocus(old, () => { old.replaceWith(fresh); return fresh; });
    sections.set(key, fresh);
  }

  const ctx: AccountContext = {
    accountId,
    accountAddress,
    settings: () => settings,
    isDisposed: () => disposed,
    run,
    render: renderSection,
    sectionError,
    setSectionError,
  };
  const signatures = createSignaturesSection(ctx);
  const BUILDERS: Record<Key, SectionBuilder> = {
    ...createConnectionSections(ctx),
    ...createRightsSections(ctx),
    signatures: signatures.build,
    folders: createFoldersSection(ctx),
    instructions: createInstructionsSection(ctx),
    keyword: createKeywordSection(ctx),
    agent_keyword: createAgentKeywordSection(ctx),
  };

  function renderAll(): void {
    sections.clear();
    for (const k of keys) renderSection(k);
    root.replaceChildren(...keys.map((k) => sections.get(k)!));
  }

  async function load(): Promise<void> {
    try {
      const fresh = await api.getAccountSettings(accountId);
      if (disposed) return;
      settings = fresh;
      renderAll();
    } catch (e) {
      if (!disposed) setError(loadError, errorText(e));
    }
  }
  void load();

  return () => {
    disposed = true;
    root.replaceChildren();
  };
}
