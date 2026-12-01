import type { AccountSettings } from '../api';
import type { AccountSectionKey } from './account';

export interface RunOptions {
  /** Runs after a successful answer, before the sections are re-rendered. */
  after?: () => void;
  /** `false` drops the draft input of the own section. Default `true`. */
  keep?: boolean;
}

/** What a section module gets from the mount: the account, the shown settings, and the ways to change them. */
export interface AccountContext {
  readonly accountId: number;
  readonly accountAddress: string;
  /** The settings shown now; `null` before the first load. */
  settings(): AccountSettings | null;
  isDisposed(): boolean;
  /**
   * Runs a command; on success re-renders the affected sections from the answer, on failure
   * shows the error in the section of `key`.
   */
  run(call: () => Promise<AccountSettings>, key: AccountSectionKey, opts?: RunOptions): Promise<boolean>;
  /** Rebuilds one section; `keep` carries unsaved input over (default `true`). */
  render(key: AccountSectionKey, keep?: boolean): void;
  /** A new error line for a section builder, showing the section's error. */
  sectionError(key: AccountSectionKey): HTMLElement;
  /** Sets the error of a section and shows it in the section's live line. */
  setSectionError(key: AccountSectionKey, text: string | null): void;
}

export type SectionBuilder = (s: AccountSettings) => HTMLElement;
