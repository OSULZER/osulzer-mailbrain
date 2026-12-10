import { api, type AccountSettings, type FolderRoleSetting } from '../api';
import { el } from '../dom';
import { t } from '../i18n';
import type { AccountContext, SectionBuilder } from './account-context';
import { field, section } from './controls';

/** The status line under a role's select: the detected folder, or the request to choose one. */
function roleStatus(r: FolderRoleSetting): string | null {
  if (r.source === 'override') return null;
  return r.folder_path === null ? t('folders.none_found') : t('folders.detected', { path: r.folder_path });
}

/** The page „Ordner“: which folder serves as trash, archive, drafts, sent and junk. */
export function createFoldersSection(ctx: AccountContext): SectionBuilder {
  const { accountId, run, sectionError } = ctx;

  function foldersSection(s: AccountSettings): HTMLElement {
    const sec = section(t('folders.title'), 'set-folders-title');
    const err = sectionError('folders');
    const list = el('div', 'folder-roles');
    for (const r of s.folder_roles) {
      const select = el('select');
      const auto = el('option', undefined, t('folders.auto'));
      auto.value = '';
      select.append(auto);
      // A trash folder is only offered for the trash, a junk folder only for the junk role.
      const offered = s.folders.filter((f) => (f.role !== 'trash' || r.role === 'trash') && (f.role !== 'junk' || r.role === 'junk'));
      for (const f of offered) {
        const o = el('option', undefined, f.path);
        o.value = String(f.id);
        select.append(o);
      }
      const saved = r.source === 'override' && r.folder_id !== null ? String(r.folder_id) : '';
      select.value = saved;
      select.addEventListener('change', () => {
        const id = select.value === '' ? null : Number(select.value);
        void run(() => api.setFolderRole(accountId, r.role, id), 'folders', { keep: false })
          .then((ok) => {
            // Refused: back to what is saved (the error stays visible).
            if (!ok) select.value = saved;
          });
      });
      const row = field(t(`folder_role.${r.role}`), select, `set-folder-${r.role}`);
      const status = roleStatus(r);
      if (status !== null) row.append(el('p', 'muted', status));
      list.append(row);
    }
    sec.append(
      list,
      el('p', 'muted', t('folders.hint')),
      err,
    );
    return sec;
  }

  return foldersSection;
}
