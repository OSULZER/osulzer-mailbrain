import { afterEach, expect, test } from 'vitest';
import type { AccountStatus } from './api';
import { setLanguage } from './i18n';
import { remaining } from './progress';
import { createAccountForm } from './account-form';
import { lastSyncLabel, progressLabel, removeConfirmText, stateLabel } from './status';

afterEach(() => setLanguage('de'));

const account: AccountStatus = {
  account_id: 1, address: 'a@b.at', sync_state: 'syncing', last_sync_at: null, last_error: null,
  total_messages: 12500, headers_synced: 4000, text_synced: 2500, text_failed: 3, indexed: 2000,
  attachments_total: 0, attachments_done: 0, attachments_failed: 0, attachments_skipped_size: 0,
};

test('status texts are English after switching the language', () => {
  setLanguage('en');
  expect(stateLabel(account)).toBe('Syncing');
  expect(progressLabel(account)).toBe('2,500 of 12,500 emails, 3 unreadable');
  expect(lastSyncLabel({ ...account, last_sync_at: 700 }, 1000)).toBe('5 min ago');
  const at = new Date(2026, 2, 5, 12, 0, 0).getTime() / 1000;
  expect(lastSyncLabel({ ...account, last_sync_at: at }, at + 3 * 86400)).toBe('05/03/2026');
  expect(removeConfirmText('a@b.at')).toContain('Remove account “a@b.at”?');
  expect(remaining(0, 9600, 2)).toBe('about 1 h 20 min');
});

test('the connect form is English after switching the language', () => {
  setLanguage('en');
  const form = createAccountForm(() => {}, { onCancel: () => {} });
  expect(form.querySelector('h2')!.textContent).toBe('Connect account');
  expect(form.textContent).toContain('Outgoing server (SMTP)');
  expect(form.textContent).toContain('Cancel');
});
