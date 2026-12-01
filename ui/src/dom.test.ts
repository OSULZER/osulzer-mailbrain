import { afterEach, expect, test, vi } from 'vitest';
import { button, el, formatDateTime, keepFocus, subscribe } from './dom';

test('dates are formatted in the app locale in the given time zone', () => {
  // 2023-11-14T22:13:20Z
  expect(formatDateTime(1_700_000_000, 'UTC')).toBe('14.11.23, 22:13');
  expect(formatDateTime(1_700_000_000, 'Europe/Vienna')).toBe('14.11.23, 23:13');
});

test('subscribe removes a listener that arrives after the unsubscribe', async () => {
  const off = vi.fn();
  const stop = subscribe(Promise.resolve(off));
  stop();
  await new Promise((r) => setTimeout(r, 0));
  expect(off).toHaveBeenCalledTimes(1);
});

afterEach(() => {
  document.body.replaceChildren();
});

test('keepFocus focuses the rebuilt element with the same id', () => {
  const scope = el('div');
  document.body.append(scope);
  const old = el('input'); old.id = 'x'; scope.append(old); old.focus();
  keepFocus(scope, () => { const n = el('input'); n.id = 'x'; scope.replaceChildren(n); return scope; });
  expect(document.activeElement).toBe(scope.querySelector('#x'));
  expect(document.activeElement).not.toBe(old);
});

test('keepFocus restores selection and scroll of a textarea', () => {
  const scope = el('div');
  document.body.append(scope);
  const t = el('textarea'); t.id = 't'; t.value = 'abcdefgh'; scope.append(t);
  t.focus();
  t.setSelectionRange(2, 5);
  t.scrollTop = 0;
  const t2 = el('textarea'); t2.id = 't'; t2.value = 'abcdefgh';
  keepFocus(scope, () => { scope.replaceChildren(t2); return scope; });
  expect(document.activeElement).toBe(t2);
  expect([t2.selectionStart, t2.selectionEnd]).toEqual([2, 5]);
  expect(t2.scrollTop).toBe(0);
});

test('keepFocus leaves a focus outside the scope alone', () => {
  const scope = el('div');
  const outside = button('Draußen');
  document.body.append(scope, outside);
  const inner = el('input'); inner.id = 'x'; scope.append(inner);
  outside.focus();
  keepFocus(scope, () => { const n = el('input'); n.id = 'x'; scope.replaceChildren(n); return scope; });
  expect(document.activeElement).toBe(outside);
});

test('keepFocus does not move the focus for an element without id', () => {
  const scope = el('div');
  document.body.append(scope);
  const old = el('input'); scope.append(old); old.focus();
  keepFocus(scope, () => { scope.replaceChildren(el('input')); return scope; });
  expect(document.activeElement).toBe(document.body);
});
