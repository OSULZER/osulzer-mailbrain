import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { SpamRating, SpamSettings } from './api';

vi.mock('./api', async (importOriginal) => {
  const real = await importOriginal<typeof import('./api')>();
  const m = () => vi.fn();
  return {
    ...real,
    api: {
      ...real.api,
      getSpamSettings: m(), setSpamFilter: m(), setSpamSound: m(), setSpamThreshold: m(), getSpamRatings: m(),
      onSpamMoved: m(), onSpamRated: m(), onActivity: m(),
    },
  };
});

const { api } = await import('./api');
const { mountSpamSettings } = await import('./settings/account-spam');
const { setLanguage } = await import('./i18n');
const { formatDateTime } = await import('./dom');

const settle = () => new Promise((r) => setTimeout(r, 0));

const spam = (over: Partial<SpamSettings> = {}): SpamSettings => ({
  enabled: true, endpoint_set: true, endpoint_private: true, threshold: 80, junk_folder: 'Spam', junk_is_inbox: false,
  sound: false, waiting: 0, ...over,
});
const rating = (over: Partial<SpamRating> = {}): SpamRating => ({
  id: 1, ts: 1_780_000_000, from_addr: 'a@example.com', subject: 'Hallo', score: 40, moved: false, reason: 'Sieht normal aus.', ...over,
});

let moved: (accountId: number) => void;
let rated: (accountId: number) => void;
let offs: () => void;

beforeEach(() => {
  vi.resetAllMocks();
  document.body.replaceChildren();
  offs = vi.fn<() => void>();
  vi.mocked(api.onSpamMoved).mockImplementation((cb) => { moved = cb; return Promise.resolve(offs); });
  vi.mocked(api.onSpamRated).mockImplementation((cb) => { rated = cb; return Promise.resolve(offs); });
  vi.mocked(api.getSpamSettings).mockResolvedValue(spam());
  vi.mocked(api.getSpamRatings).mockResolvedValue([]);
});
afterEach(() => setLanguage('de'));

async function open(s: SpamSettings = spam(), ratings: SpamRating[] = []) {
  vi.mocked(api.getSpamSettings).mockResolvedValue(s);
  vi.mocked(api.getSpamRatings).mockResolvedValue(ratings);
  const root = document.createElement('div');
  document.body.append(root);
  const dispose = mountSpamSettings(root, { id: 7, address: 'a@b.at' }, () => {}, () => {});
  await settle();
  return { root, dispose };
}
const slider = (root: HTMLElement) => root.querySelector<HTMLInputElement>('#set-spam-threshold')!;
const sliderLabel = (root: HTMLElement) => root.querySelector('#set-spam-threshold-label')!.textContent;
const items = (root: HTMLElement) => [...root.querySelectorAll<HTMLElement>('#set-spam-ratings > li')];
const alerts = (root: HTMLElement) =>
  [...root.querySelectorAll<HTMLElement>('.error[role="alert"]')].filter((e) => !e.hidden).map((e) => e.textContent);
const drag = (el: HTMLInputElement, value: string) => {
  el.value = value;
  el.dispatchEvent(new Event('input', { bubbles: true }));
};
const release = (el: HTMLInputElement) => el.dispatchEvent(new Event('change', { bubbles: true }));

// --- the slider ---

test('the slider runs from 50 to 100 in steps of 5, shows the saved value and a label', async () => {
  const { root } = await open(spam({ threshold: 85 }));
  const s = slider(root);
  expect(s.type).toBe('range');
  expect([s.min, s.max, s.step]).toEqual(['50', '100', '5']);
  expect(s.value).toBe('85');
  expect(sliderLabel(root)).toBe('Verschieben ab 85 %');
});

test('the label follows the slider while dragging, nothing is saved until it is released', async () => {
  const { root } = await open();
  drag(slider(root), '95');
  expect(sliderLabel(root)).toBe('Verschieben ab 95 %');
  expect(api.setSpamThreshold).not.toHaveBeenCalled();
  vi.mocked(api.setSpamThreshold).mockResolvedValue(spam({ threshold: 95 }));
  release(slider(root));
  await settle();
  expect(api.setSpamThreshold).toHaveBeenCalledWith(7, 95);
  expect(slider(root).value).toBe('95');
  expect(sliderLabel(root)).toBe('Verschieben ab 95 %');
  expect(alerts(root)).toEqual([]);
});

test('a refusal puts the value back and shows the error', async () => {
  const { root } = await open(spam({ threshold: 80 }));
  vi.mocked(api.setSpamThreshold).mockRejectedValue({ code: 'spam_threshold_range', params: { min: 50, max: 100 } });
  drag(slider(root), '60');
  release(slider(root));
  await settle();
  expect(slider(root).value).toBe('80');
  expect(sliderLabel(root)).toBe('Verschieben ab 80 %');
  expect(alerts(root)).toEqual(['Bitte einen Wert von 50 bis 100 wählen.']);
});

test('the slider is there while the filter is off', async () => {
  const { root } = await open(spam({ enabled: false, threshold: 70 }));
  expect(slider(root).value).toBe('70');
});

// --- the list ---

test('the ratings of the mailbox are loaded and listed with an explanation above', async () => {
  const { root } = await open(spam(), [
    rating({ id: 3, score: 92, moved: true, reason: 'Gefälscht.', from_addr: 'x@evil.example', subject: 'Gewinn' }),
    rating({ id: 2, score: null, moved: false, reason: 'Keine Zahl.', subject: null }),
  ]);
  expect(api.getSpamRatings).toHaveBeenCalledWith(7);
  expect(root.querySelector('#set-spam-ratings-title')!.textContent).toBe('Letzte Bewertungen');
  expect(root.textContent).toContain('Hier stehen die letzten 100 Mails, die das Modell bewertet hat. Mails von bekannten Absendern werden nicht bewertet.');
  const [first, second] = items(root);
  expect(items(root)).toHaveLength(2);
  expect(first.textContent).toContain(formatDateTime(1_780_000_000));
  expect(first.textContent).toContain('x@evil.example');
  expect(first.textContent).toContain('Gewinn');
  expect(first.textContent).toContain('92 %');
  expect(first.textContent).toContain('verschoben');
  expect(first.textContent).not.toContain('nicht verschoben');
  expect(first.textContent).toContain('Gefälscht.');
  expect(second.textContent).toContain('Keine Zahl.');
  expect(second.querySelector('.rating-score')!.textContent).toBe('–');
  expect(second.textContent).not.toContain('%');
});

test('a row at or above the threshold is marked; one that was not moved says so', async () => {
  const { root } = await open(spam({ threshold: 80 }), [
    rating({ id: 4, score: 85, moved: false }),
    rating({ id: 3, score: 80, moved: true }),
    rating({ id: 2, score: 79, moved: false }),
    rating({ id: 1, score: null, moved: false }),
  ]);
  const [a, b, c, d] = items(root);
  expect(a.classList.contains('rating-above')).toBe(true);
  expect(a.textContent).toContain('nicht verschoben');
  expect(b.classList.contains('rating-above')).toBe(true);
  expect(b.textContent).not.toContain('nicht verschoben');
  expect(c.classList.contains('rating-above')).toBe(false);
  expect(c.textContent).not.toContain('nicht verschoben');
  expect(d.classList.contains('rating-above')).toBe(false);
});

test('changing the threshold re-marks the rows', async () => {
  const { root } = await open(spam({ threshold: 80 }), [rating({ score: 70 })]);
  expect(items(root)[0].classList.contains('rating-above')).toBe(false);
  vi.mocked(api.setSpamThreshold).mockResolvedValue(spam({ threshold: 70 }));
  drag(slider(root), '70');
  release(slider(root));
  await settle();
  expect(items(root)[0].classList.contains('rating-above')).toBe(true);
});

test('an empty list says so', async () => {
  const { root } = await open();
  expect(items(root)).toHaveLength(0);
  expect(root.textContent).toContain('Noch keine Bewertungen.');
});

test('mail text is shown as text, never as markup', async () => {
  const { root } = await open(spam(), [rating({
    from_addr: '<img src=x onerror=alert(1)>', subject: '<b>fett</b>', reason: '<script>x</script>',
  })]);
  expect(root.querySelector('#set-spam-ratings img, #set-spam-ratings b, #set-spam-ratings script')).toBeNull();
  expect(items(root)[0].textContent).toContain('<b>fett</b>');
});

test('the list is refreshed when the filter moved a mail of this mailbox, not of another', async () => {
  const { root } = await open();
  vi.mocked(api.getSpamRatings).mockResolvedValue([rating({ id: 9, reason: 'Neu.' })]);
  moved(8);
  await settle();
  expect(items(root)).toHaveLength(0);
  moved(7);
  await settle();
  expect(items(root)).toHaveLength(1);
});

test('the list is refreshed when a rating of this mailbox was written, also one that moved nothing', async () => {
  const { root } = await open();
  vi.mocked(api.getSpamRatings).mockResolvedValue([rating({ reason: 'Neu.' })]);
  rated(8);
  await settle();
  expect(items(root)).toHaveLength(0);
  rated(7);
  await settle();
  expect(items(root)).toHaveLength(1);
});

test('the general activity event no longer reloads the list', async () => {
  await open();
  expect(api.onActivity).not.toHaveBeenCalled();
});

test('a refresh keeps the old rows when it fails and shows the error', async () => {
  const { root } = await open(spam(), [rating()]);
  vi.mocked(api.getSpamRatings).mockRejectedValue('Datenbankfehler.');
  rated(7);
  await settle();
  expect(items(root)).toHaveLength(1);
  expect(alerts(root)).toEqual(['Datenbankfehler.']);
});

test('an older answer does not replace a newer one', async () => {
  const { root } = await open();
  let first!: (r: SpamRating[]) => void;
  vi.mocked(api.getSpamRatings).mockImplementationOnce(() => new Promise((r) => { first = r; }));
  rated(7);
  vi.mocked(api.getSpamRatings).mockResolvedValue([rating({ id: 2 }), rating({ id: 1 })]);
  rated(7);
  await settle();
  first([rating({ id: 5 })]);
  await settle();
  expect(items(root)).toHaveLength(2);
});

test('dispose stops listening and a late answer is not shown', async () => {
  let late!: (r: SpamRating[]) => void;
  vi.mocked(api.getSpamRatings).mockImplementation(() => new Promise((r) => { late = r; }));
  const root = document.createElement('div');
  const dispose = mountSpamSettings(root, { id: 7, address: 'a@b.at' }, () => {}, () => {});
  await settle();
  dispose();
  expect(vi.mocked(offs)).toHaveBeenCalledTimes(2);
  late([rating()]);
  await settle();
  expect(root.children).toHaveLength(0);
});

test('the section is English', async () => {
  setLanguage('en');
  const { root } = await open(spam({ threshold: 75 }), [rating({ score: 90, moved: false })]);
  expect(sliderLabel(root)).toBe('Move from 75 %');
  expect(root.querySelector('#set-spam-ratings-title')!.textContent).toBe('Latest ratings');
  expect(root.textContent).toContain('The last 100 mails the model rated are listed here. Mail from known senders is not rated.');
  expect(items(root)[0].textContent).toContain('not moved');
});

test('the English empty state', async () => {
  setLanguage('en');
  const { root } = await open();
  expect(root.textContent).toContain('No ratings yet.');
});
