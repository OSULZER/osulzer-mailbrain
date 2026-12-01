import { api, errorText, type LanguageInfo, type UiLanguageSetting } from '../api';
import { el, errorLine, setError } from '../dom';
import { setLanguage, t } from '../i18n';
import { field, section } from './controls';
import type { SettingsPage } from './app';

/** The name of a language in that language, the same in every UI language. */
function languageName(lang: 'de' | 'en'): string {
  return t(lang === 'de' ? 'lang.de' : 'lang.en');
}

/**
 * Sprache: the language of the UI. Choosing one saves it and switches the app live
 * (`setLanguage` notifies the view, which remounts the current page).
 */
export function createLanguageSettings(): SettingsPage {
  let disposed = false;
  const root = el('div', 'settings');
  const err = errorLine();
  const sec = section(t('lang.label'), 'set-lang-title');
  const select = el('select');
  const options: Array<[UiLanguageSetting, string]> = [['system', ''], ['de', languageName('de')], ['en', languageName('en')]];
  for (const [value, label] of options) {
    const o = el('option', undefined, label);
    o.value = value;
    select.append(o);
  }
  sec.append(field(t('lang.label'), select, 'set-ui-language'), err);
  root.append(sec);

  function show(info: LanguageInfo): void {
    select.options[0].textContent = t('lang.system', { lang: languageName(info.system) });
    select.value = info.setting;
  }
  // Until the answer arrives the system option has no language to name.
  select.options[0].textContent = t('lang.system', { lang: '…' });

  select.addEventListener('change', () => {
    const chosen = select.value as UiLanguageSetting;
    setError(err, null);
    api.setUiLanguage(chosen).then((info) => {
      if (disposed) return;
      show(info);
      setLanguage(info.effective);
    }).catch((e: unknown) => {
      if (disposed) return;
      setError(err, errorText(e));
      void load();
    });
  });

  async function load(): Promise<void> {
    try {
      const info = await api.getLanguage();
      if (!disposed) show(info);
    } catch (e) {
      if (!disposed) setError(err, errorText(e));
    }
  }
  void load();
  return { root, dispose() { disposed = true; } };
}
