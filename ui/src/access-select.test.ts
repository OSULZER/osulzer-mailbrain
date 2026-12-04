import { expect, test, vi } from 'vitest';
import { createLevelSelect } from './access-select';

test('offers the four levels and shows the given one', () => {
  const select = createLevelSelect(2, () => {});
  expect([...select.options].map((o) => [o.value, o.textContent])).toEqual([
    ['0', '0 Kein Zugriff'],
    ['1', '1 Nur lesen'],
    ['2', '2 Entwürfe anlegen'],
    ['3', '3 Voll: senden, verschieben, markieren, Papierkorb'],
  ]);
  expect(select.value).toBe('2');
});

test('reports the chosen level as a number', () => {
  const onChange = vi.fn();
  const select = createLevelSelect(1, onChange);
  select.value = '3';
  select.dispatchEvent(new Event('change', { bubbles: true }));
  expect(onChange).toHaveBeenCalledWith(3);
});
