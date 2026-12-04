import { expect, test, vi } from 'vitest';
import { createLevelSelect } from './access-select';

const settle = () => new Promise((r) => setTimeout(r, 0));

/** The select inside an `.access-row` in a list, as every caller places it. */
function mounted(level: 0 | 1 | 2 | 3, onChange: Parameters<typeof createLevelSelect>[1]) {
  const list = document.createElement('div');
  const row = document.createElement('label');
  row.className = 'access-row';
  const select = createLevelSelect(level, onChange);
  row.append(select);
  list.append(row);
  document.body.replaceChildren(list);
  return { list, row, select };
}

function pick(select: HTMLSelectElement, value: string) {
  select.value = value;
  select.dispatchEvent(new Event('change', { bubbles: true }));
}

const question = () => document.querySelector<HTMLElement>('.confirm[role="group"]');
const answer = (text: string) =>
  [...question()!.querySelectorAll('button')].find((b) => b.textContent === text)!.click();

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

test('reports levels below full at once, as a number', () => {
  const onChange = vi.fn();
  const { select } = mounted(1, onChange);
  pick(select, '2');
  expect(onChange).toHaveBeenCalledWith(2);
  pick(select, '0');
  expect(onChange).toHaveBeenLastCalledWith(0);
  expect(question()).toBeNull();
});

test('full access asks below the row and reports only after the confirmation', () => {
  const onChange = vi.fn();
  const { row, select } = mounted(1, onChange);
  pick(select, '3');
  expect(onChange).not.toHaveBeenCalled();
  expect(select.value).toBe('1');
  expect(row.nextElementSibling).toBe(question());
  expect(question()!.getAttribute('aria-label')).toBe('Volle Rechte bestätigen');
  expect(question()!.textContent).toContain('Wirklich erhöhen?');
  answer('Erhöhen');
  expect(onChange).toHaveBeenCalledWith(3);
  expect(select.value).toBe('3');
  expect(question()).toBeNull();
});

test('cancelling keeps the previous level and reports nothing', () => {
  const onChange = vi.fn();
  const { select } = mounted(2, onChange);
  pick(select, '3');
  answer('Abbrechen');
  expect(question()).toBeNull();
  expect(select.value).toBe('2');
  expect(onChange).not.toHaveBeenCalled();
});

test('choosing another level while the question is open closes it', () => {
  const onChange = vi.fn();
  const { select } = mounted(2, onChange);
  pick(select, '3');
  pick(select, '1');
  expect(question()).toBeNull();
  expect(onChange).toHaveBeenCalledTimes(1);
  expect(onChange).toHaveBeenCalledWith(1);
});

test('a failed save goes back to the previous level, and the next choice starts from there', async () => {
  const onChange = vi.fn(async (_level: number) => false);
  const { select } = mounted(1, onChange);
  pick(select, '3');
  answer('Erhöhen');
  await settle();
  expect(select.value).toBe('1');
  onChange.mockRejectedValueOnce(new Error('weg'));
  pick(select, '2');
  await settle();
  expect(select.value).toBe('1');
  onChange.mockResolvedValueOnce(true);
  pick(select, '0');
  await settle();
  expect(select.value).toBe('0');
  // level 1 again is a change from the saved 0, so it is reported
  onChange.mockResolvedValueOnce(true);
  pick(select, '1');
  expect(onChange).toHaveBeenLastCalledWith(1);
});
