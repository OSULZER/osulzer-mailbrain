import type { Code } from './codes';
import type { de } from './de';

/** The message codes that have no text in the dictionaries (empty when none is missing). */
type MissingText = Exclude<`msg.${Code}`, keyof typeof de>;

/**
 * A code without a `msg.<code>` text makes this a compile error: `true` is not assignable to
 * the union of the missing keys. Checked by `tsc` in `pnpm build`.
 */
export const everyCodeHasText: [MissingText] extends [never] ? true : MissingText = true;
