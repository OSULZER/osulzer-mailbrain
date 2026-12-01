import { expect, test } from 'vitest';
import { formatNumber, mailCount } from './format';

test('numbers are grouped with a dot', () => {
  expect(formatNumber(120000)).toBe('120.000');
  expect(formatNumber(999)).toBe('999');
});

test('mailCount uses the singular only for one', () => {
  expect(mailCount(1)).toBe('1 Mail');
  expect(mailCount(0)).toBe('0 Mails');
  expect(mailCount(12500)).toBe('12.500 Mails');
});
