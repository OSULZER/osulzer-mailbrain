import { afterEach, describe, expect, it } from 'vitest';
import { errorText, type UiMessage } from '../api';
import { getLanguage, messageText, onLanguageChange, plural, setLanguage, t } from './index';
import type { Code } from './codes';

describe('i18n', () => {
  it('defaults to German before any setLanguage', () => {
    expect(getLanguage()).toBe('de');
  });

  describe('after setLanguage', () => {
    afterEach(() => setLanguage('de'));

    it('keeps the document language in step', () => {
      setLanguage('en');
      expect(document.documentElement.lang).toBe('en');
      setLanguage('de');
      expect(document.documentElement.lang).toBe('de');
    });

    it('fills {name} placeholders', () => {
      expect(t('msg.legacy_text', { text: 'Hallo' })).toBe('Hallo');
    });

    it('renders a missing param as an empty string', () => {
      expect(t('msg.legacy_text')).toBe('');
      expect(messageText({ code: 'legacy_text' })).toBe('');
    });

    it('formats {n:n} per locale and leaves plain numbers alone', () => {
      setLanguage('de');
      expect(plural('mails', 12500)).toBe('12.500 Mails');
      expect(t('msg.legacy_text', { text: 47600 })).toBe('47600');
      setLanguage('en');
      expect(plural('mails', 12500)).toBe('12,500 emails');
      expect(t('msg.legacy_text', { text: 47600 })).toBe('47600');
    });

    it('picks the singular for 1', () => {
      expect(plural('mails', 1)).toBe('1 Mail');
      setLanguage('en');
      expect(plural('mails', 1)).toBe('1 email');
    });

    it('messageText uses msg.<code>; an unknown code falls back to msg.internal', () => {
      expect(messageText({ code: 'legacy_text', params: { text: 'Alt' } })).toBe('Alt');
      expect(messageText({ code: 'nope' as Code })).toBe(t('msg.internal'));
      expect(messageText({ code: 'toString' as Code })).toBe(t('msg.internal'));
    });

    it('messageText renders a nested message and translates a folder role', () => {
      const m: UiMessage = {
        code: 'refusal_blocked_draft_not_saved',
        params: { reason: { code: 'refusal_no_folder', params: { role: 'drafts' } } },
      };
      expect(messageText(m)).toBe(
        'Nicht gesendet: Empfänger nicht erlaubt. Der Entwurf konnte nicht gespeichert werden: Das Konto hat keinen Ordner „Entwürfe“.',
      );
      setLanguage('en');
      expect(messageText(m)).toBe(
        'Not sent: recipient not allowed – the draft could not be saved: The account has no “Drafts” folder.',
      );
    });

    it('messageText counts nested nouns per language', () => {
      const done: UiMessage = {
        code: 'style_done_skipped',
        params: {
          mails: { code: 'style_mails_other', params: { n: 12500 } },
          skipped: { code: 'style_skipped_one', params: { n: 1 } },
        },
      };
      expect(messageText(done)).toBe('12.500 Mails · 1 englische Mail nicht berücksichtigt');
      setLanguage('en');
      expect(messageText(done)).toBe('12,500 emails · 1 English email not taken into account');
    });

    it('{name|one|other} picks the singular for 1 and the plural otherwise', () => {
      const sent = (n: number): UiMessage => ({ code: 'sent', params: { n } });
      expect(messageText(sent(1))).toBe('Gesendet an 1 Empfänger');
      setLanguage('en');
      expect(messageText(sent(1))).toBe('Sent to 1 recipient');
      expect(messageText(sent(3))).toBe('Sent to 3 recipients');
      const forwarded: UiMessage = {
        code: 'with_attachments',
        params: { base: { code: 'forwarded', params: { n: 3 } }, k: 2 },
      };
      expect(messageText(forwarded)).toBe('Forwarded to 3 recipients with 2 attachments');
      setLanguage('de');
      expect(messageText(forwarded)).toBe('Weitergeleitet an 3 Empfänger mit 2 Anhängen');
    });

    it('messageText translates the entity of a not-found result', () => {
      const m: UiMessage = { code: 'error_not_found', params: { entity: 'folder' } };
      expect(messageText(m)).toBe('Fehler: Ordner nicht gefunden');
      setLanguage('en');
      expect(messageText(m)).toBe('Error: folder not found');
    });

    it('onLanguageChange fires once per change and not after unsubscribe', () => {
      let calls = 0;
      const off = onLanguageChange(() => calls++);
      setLanguage('en');
      expect(calls).toBe(1);
      setLanguage('en');
      expect(calls).toBe(1);
      off();
      setLanguage('de');
      expect(calls).toBe(1);
    });

    it('errorText handles messages, strings and anything else', () => {
      expect(errorText({ code: 'internal' })).toBe(t('msg.internal'));
      expect(errorText('x')).toBe('x');
      expect(errorText(null)).toBe(t('error.unexpected'));
      setLanguage('en');
      expect(errorText(null)).toBe('Unexpected error. Please try again.');
    });
  });
});
