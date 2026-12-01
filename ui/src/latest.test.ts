import { expect, test } from 'vitest';
import { latestAnswer } from './latest';

test('an answer is accepted unless a newer one was accepted', () => {
  const l = latestAnswer();
  const a = l.start();
  const b = l.start();
  expect(l.accept(b)).toBe(true);
  expect(l.accept(a)).toBe(false);
});

test('an older answer is accepted while the newer call is still open', () => {
  const l = latestAnswer();
  const a = l.start();
  l.start();
  expect(l.accept(a)).toBe(true);
});

test('only the last started call is the newest', () => {
  const l = latestAnswer();
  const a = l.start();
  expect(l.isNewest(a)).toBe(true);
  const b = l.start();
  expect([l.isNewest(a), l.isNewest(b)]).toEqual([false, true]);
});

test('invalidate overtakes every started call but not the next one', () => {
  const l = latestAnswer();
  const a = l.start();
  l.invalidate();
  expect(l.isNewest(a)).toBe(false);
  expect(l.accept(a)).toBe(true);
  expect(l.isNewest(l.start())).toBe(true);
});
