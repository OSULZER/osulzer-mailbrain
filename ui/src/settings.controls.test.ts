import { expect, test } from 'vitest';
import { parseIntInRange, textInput } from './settings/controls';

test('parseIntInRange accepts whole numbers in the range, trimmed', () => {
  expect(parseIntInRange('1', 1, 65535)).toBe(1);
  expect(parseIntInRange(' 465 ', 1, 65535)).toBe(465);
  expect(parseIntInRange('65535', 1, 65535)).toBe(65535);
});

test('parseIntInRange refuses everything else', () => {
  for (const raw of ['', ' ', '0', '65536', '-1', '+5', '1.5', '1e3', '12a', '0x10', '99999999999999999999']) {
    expect(parseIntInRange(raw, 1, 65535), raw).toBeNull();
  }
});

test('textInput can mark the input required', () => {
  expect(textInput('text', { required: true }).required).toBe(true);
  expect(textInput().required).toBe(false);
});
