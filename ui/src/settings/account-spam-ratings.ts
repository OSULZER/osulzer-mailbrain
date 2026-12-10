import { api, errorText, type SpamRating } from '../api';
import { el, errorLine, formatDateTime, setError, subscribe } from '../dom';
import { t } from '../i18n';
import { latestAnswer } from '../latest';
import { section } from './controls';

/** What the score column shows for an answer without a usable score. */
const NO_SCORE = '–';

export interface Ratings {
  root: HTMLElement;
  /** The threshold the rows are marked against; takes effect at once, without asking the backend. */
  setThreshold(threshold: number): void;
  dispose(): void;
}

/**
 * The list „Letzte Bewertungen“ of a mailbox: what the spam model rated, newest first as the
 * backend delivers it (it keeps 100). A row at or above the threshold is marked, and says so
 * when its mail was not moved. It loads when created (the page is shown) and again when the
 * filter wrote a rating (`spam-rated`) or moved a mail (`spam-moved`) of this mailbox. All mail-derived text goes in as text.
 */
export function createRatings(accountId: number): Ratings {
  let disposed = false;
  let ratings: SpamRating[] = [];
  let threshold: number | null = null;
  const calls = latestAnswer();

  const sec = section(t('spam.ratings_title'), 'set-spam-ratings-title');
  const list = el('ul', 'plain-list');
  list.id = 'set-spam-ratings';
  const empty = el('p', 'muted', t('spam.ratings_empty'));
  const err = errorLine();
  sec.append(el('p', 'muted', t('spam.ratings_hint')), empty, list, err);

  function renderRow(r: SpamRating): HTMLElement {
    const above = r.score !== null && threshold !== null && r.score >= threshold;
    const li = el('li', above ? 'rating rating-above' : 'rating');
    const head = el('div', 'rating-head');
    head.append(
      el('span', 'muted', formatDateTime(r.ts)),
      el('strong', 'rating-from', r.from_addr),
      el('span', 'rating-subject', r.subject ?? t('spam.rating_no_subject')),
      el('span', 'rating-score', r.score === null ? NO_SCORE : `${r.score} %`),
    );
    if (r.moved) head.append(el('span', 'rating-mark', t('spam.rating_moved')));
    else if (above) head.append(el('span', 'muted', t('spam.rating_not_moved')));
    li.append(head);
    if (r.reason) li.append(el('p', 'muted rating-reason', r.reason));
    return li;
  }

  function render(): void {
    if (disposed) return;
    empty.hidden = ratings.length > 0;
    list.replaceChildren(...ratings.map(renderRow));
  }

  async function refresh(): Promise<void> {
    const mine = calls.start();
    try {
      const fresh = await api.getSpamRatings(accountId);
      if (disposed || !calls.accept(mine)) return;
      ratings = fresh;
      setError(err, null);
      render();
    } catch (e) {
      if (!disposed && calls.isNewest(mine)) setError(err, errorText(e));
    }
  }

  render();
  void refresh();
  const offMoved = subscribe(api.onSpamMoved((id) => {
    if (id === accountId) void refresh();
  }));
  const offRated = subscribe(api.onSpamRated((id) => {
    if (id === accountId) void refresh();
  }));

  return {
    root: sec,
    setThreshold(n) {
      threshold = n;
      render();
    },
    dispose() {
      disposed = true;
      offMoved();
      offRated();
    },
  };
}
