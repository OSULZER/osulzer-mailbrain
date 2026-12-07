import { api, errorText, type AccountSettings, type Signature, type SignatureCandidate } from '../api';
import { button, el } from '../dom';
import { messageText, plural, t } from '../i18n';
import { latestAnswer } from '../latest';
import type { AccountContext, RunOptions, SectionBuilder } from './account-context';
import { field, section, submitButton, textArea, textInput } from './controls';

const SOURCE_LABELS = { thunderbird: 'Thunderbird', outlook: 'Outlook' } as const;

/** The signatures section, and the failed search it shows in its error line besides its own error. */
export interface SignaturesSection {
  build: SectionBuilder;
  /** Why the search for signatures failed; `null` when it did not. */
  candidateError(): string | null;
}

/** The page „Signaturen“: the signatures of the account and the import from Thunderbird or Outlook. */
export function createSignaturesSection(ctx: AccountContext): SignaturesSection {
  const { accountId, accountAddress, render: renderSection, sectionError, setSectionError } = ctx;
  let editing: number | 'new' | null = null;
  let confirmDelete: number | null = null;
  /** The found signatures while the import list is open; `null` when it is closed. */
  let candidates: SignatureCandidate[] | null = null;
  let candidatesBusy = false;
  const candidateCalls = latestAnswer();
  /** Why the search for signatures failed; shown in the signatures section until the next action there. */
  let candidateError: string | null = null;

  /** Opening another form or prompt in the section: the shown error belongs to an earlier action. */
  const clearError = (): void => {
    candidateError = null;
    setSectionError('signatures', null);
  };

  /** Every signature command: it ends the shown failed search. */
  const run = (call: () => Promise<AccountSettings>, opts?: RunOptions): Promise<boolean> => {
    candidateError = null;
    return ctx.run(call, 'signatures', opts);
  };

  function signatureForm(existing: Signature | null): HTMLElement {
    const form = el('form', 'settings-form signature-form');
    form.noValidate = true;
    const name = textInput();
    name.maxLength = 60;
    name.value = existing?.name ?? '';
    const text = textArea(4);
    text.value = existing?.text ?? '';
    const html = textArea(4);
    html.value = existing?.html ?? '';
    const file = textInput();
    file.placeholder = t('signatures.file_placeholder');
    file.value = existing?.file_path ?? '';
    const cancel = button(t('common.cancel'));
    cancel.addEventListener('click', () => {
      editing = null;
      setSectionError('signatures', null);
      renderSection('signatures', false);
    });
    const actions = el('div', 'actions');
    const save = submitButton(t('common.save'));
    actions.append(save, cancel);
    form.append(
      field(t('signatures.name'), name, 'set-sig-name'),
      field(t('signatures.text'), text, 'set-sig-text'),
      field(t('signatures.html'), html, 'set-sig-html'),
      el('p', 'muted', t('signatures.html_hint')),
      field(t('signatures.file'), file, 'set-sig-file'),
      el('p', 'muted', t('signatures.file_hint')),
      actions,
    );
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      if (save.disabled) return;
      const h = html.value.trim() === '' ? null : html.value;
      const f = file.value.trim() === '' ? null : file.value.trim();
      save.disabled = true;
      void run(
        () => existing
          ? api.updateSignature(accountId, existing.id, name.value, text.value, h, f)
          : api.createSignature(accountId, name.value, text.value, h, f),
        { keep: false, after: () => { editing = null; } },
      ).then((ok) => {
        if (!ok) save.disabled = false;
      });
    });
    return form;
  }

  function badge(text: string): HTMLElement {
    const b = el('wa-badge', 'badge', text);
    b.setAttribute('variant', 'brand');
    return b;
  }

  function signatureRow(sig: Signature): HTMLElement {
    const li = el('li', 'sig');
    const head = el('div', 'sig-head');
    head.append(el('strong', undefined, sig.name));
    if (sig.is_default) head.append(badge(t('signatures.default_badge')));
    if (sig.image_count > 0) head.append(el('span', 'muted', imageCount(sig.image_count)));
    if (sig.source) head.append(el('span', 'muted', t('signatures.imported_from', { source: SOURCE_LABELS[sig.source] })));
    li.append(head);
    if (sig.file_path) li.append(el('p', 'muted', t('signatures.from_file', { path: sig.file_path })));
    const actions = el('div', 'actions');
    const edit = button(t('signatures.edit'));
    edit.id = `set-sig-${sig.id}-edit`;
    edit.setAttribute('aria-label', t('signatures.edit_aria', { name: sig.name }));
    edit.addEventListener('click', () => {
      editing = sig.id;
      confirmDelete = null;
      clearError();
      renderSection('signatures', false);
    });
    actions.append(edit);
    if (!sig.is_default) {
      const def = button(t('signatures.make_default'));
      def.id = `set-sig-${sig.id}-default`;
      def.setAttribute('aria-label', t('signatures.default_aria', { name: sig.name }));
      def.addEventListener('click', () => void run(() => api.setDefaultSignature(accountId, sig.id)));
      actions.append(def);
    }
    const del = button(t('common.delete'), 'danger');
    del.id = `set-sig-${sig.id}-delete`;
    del.setAttribute('aria-label', t('signatures.delete_aria', { name: sig.name }));
    del.addEventListener('click', () => {
      confirmDelete = sig.id;
      clearError();
      renderSection('signatures');
    });
    actions.append(del);
    li.append(actions);

    if (confirmDelete === sig.id) {
      const box = el('div', 'confirm');
      box.setAttribute('role', 'group');
      box.setAttribute('aria-label', t('signatures.delete_label'));
      const yes = button(t('common.delete'), 'danger');
      const no = button(t('common.cancel'));
      yes.addEventListener('click', () =>
        void run(() => api.deleteSignature(accountId, sig.id), { after: () => { confirmDelete = null; } }));
      no.addEventListener('click', () => {
        confirmDelete = null;
        renderSection('signatures');
      });
      const row = el('div', 'actions');
      row.append(yes, no);
      box.append(el('p', undefined, t('signatures.delete_question', { name: sig.name })), row);
      li.append(box);
    }
    return li;
  }

  function imageCount(n: number): string {
    return plural('signatures.image', n);
  }

  function matchesAccount(c: SignatureCandidate): boolean {
    return accountAddress !== '' && c.address !== null && c.address.toLowerCase() === accountAddress.toLowerCase();
  }

  function candidateItem(c: SignatureCandidate): HTMLElement {
    const li = el('li', 'sig candidate');
    const head = el('div', 'sig-head');
    head.append(el('strong', undefined, c.name), el('span', 'muted', SOURCE_LABELS[c.source]));
    if (c.address) head.append(el('span', 'muted', c.address));
    if (matchesAccount(c)) head.append(badge(t('signatures.matches')));
    li.append(head);
    if (c.image_count > 0) li.append(el('p', 'muted', t('signatures.contains', { images: imageCount(c.image_count) })));
    if (c.skipped_images.length > 0) {
      li.append(el('p', 'muted', t('signatures.skipped', { list: c.skipped_images.map((i) => `${i.file}: ${messageText(i.reason)}`).join('; ') })));
    }
    const take = button(t('signatures.take'), 'primary');
    take.setAttribute('aria-label', t('signatures.take_aria', { name: c.name }));
    take.addEventListener('click', () => {
      take.disabled = true;
      void run(() => api.importSignature(accountId, c.id, null), {
        keep: false,
        after: () => { candidates = null; },
      }).then((ok) => {
        if (!ok) take.disabled = false;
      });
    });
    const actions = el('div', 'actions');
    actions.append(take);
    li.append(actions);
    return li;
  }

  /** The import entry: the button, or the list of found signatures. */
  function importBox(): HTMLElement {
    const box = el('div', 'sig-import');
    if (candidates === null) {
      const open = button(candidatesBusy ? t('signatures.searching') : t('signatures.import'));
      open.id = 'set-sig-import';
      open.disabled = candidatesBusy;
      open.addEventListener('click', () => {
        if (candidatesBusy) return;
        clearError();
        candidatesBusy = true;
        const mine = candidateCalls.start();
        renderSection('signatures');
        api.listSignatureCandidates().then(
          (found) => {
            if (ctx.isDisposed() || !candidateCalls.isNewest(mine)) return;
            candidatesBusy = false;
            candidates = found;
            renderSection('signatures');
          },
          (e) => {
            // Closed or searched again: nobody waits for this answer.
            if (ctx.isDisposed() || !candidateCalls.isNewest(mine)) return;
            candidatesBusy = false;
            candidateError = errorText(e);
            renderSection('signatures');
          },
        );
      });
      box.append(open);
      return box;
    }
    const close = button(t('activity.close'));
    close.addEventListener('click', () => {
      candidates = null;
      candidateCalls.invalidate();
      clearError();
      renderSection('signatures');
    });
    if (candidates.length === 0) {
      box.append(el('p', 'muted', t('signatures.none_found')));
    } else {
      const list = el('ul', 'plain-list');
      // Signatures that belong to this account first; the order is otherwise kept.
      const sorted = [...candidates].sort((a, b) => Number(matchesAccount(b)) - Number(matchesAccount(a)));
      for (const c of sorted) list.append(candidateItem(c));
      box.append(list);
    }
    box.append(close);
    return box;
  }

  function signaturesSection(s: AccountSettings): HTMLElement {
    const sec = section(t('signatures.title'), 'set-sig-title');
    const err = sectionError('signatures');
    if (s.signatures.length === 0) sec.append(el('p', 'muted', t('signatures.empty')));
    else {
      const list = el('ul', 'plain-list');
      for (const sig of s.signatures) {
        if (editing === sig.id) {
          const li = el('li', 'sig');
          li.append(signatureForm(sig));
          list.append(li);
        } else {
          list.append(signatureRow(sig));
        }
      }
      sec.append(list);
    }
    if (editing === 'new') sec.append(signatureForm(null));
    else {
      const add = button(t('signatures.add'));
      add.addEventListener('click', () => {
        editing = 'new';
        clearError();
        renderSection('signatures', false);
      });
      sec.append(add);
    }
    sec.append(importBox(), err);
    return sec;
  }

  return { build: signaturesSection, candidateError: () => candidateError };
}
