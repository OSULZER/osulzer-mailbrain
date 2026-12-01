/** Numbers the calls of one view, so a late answer never replaces a newer one. */
export interface LatestAnswer {
  /** Registers a call that is starting and returns its ticket. */
  start(): number;
  /** True when no answer of a newer ticket was accepted yet; the ticket is then recorded as the shown one. */
  accept(ticket: number): boolean;
  /** True when no call started (and `invalidate` did not run) after `ticket`. */
  isNewest(ticket: number): boolean;
  /** Makes every call started so far overtaken for `isNewest`; `accept` is unaffected. */
  invalidate(): void;
}

export function latestAnswer(): LatestAnswer {
  let seq = 0;
  let applied = 0;
  return {
    start: () => ++seq,
    accept(ticket) {
      if (ticket <= applied) return false;
      applied = ticket;
      return true;
    },
    isNewest: (ticket) => ticket === seq,
    invalidate() {
      seq++;
    },
  };
}
