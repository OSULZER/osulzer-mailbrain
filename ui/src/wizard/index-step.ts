import { api, type IndexOverview } from '../api';
import { el, subscribe } from '../dom';
import { formatNumber } from '../format';
import { t } from '../i18n';
import { stages, type Stage } from '../progress';
import { formatBytes } from '../status';

interface Row {
  root: HTMLElement;
  title: HTMLElement;
  count: HTMLElement;
  bar: HTMLElement;
}

function row(): Row {
  const root = el('div', 'wizard-progress');
  const head = el('div', 'wizard-row');
  const title = el('span');
  const count = el('span', 'muted');
  head.append(title, count);
  const bar = el('wa-progress-bar');
  root.append(head, bar);
  return { root, title, count, bar };
}

function draw(r: Row, stage: Stage, title: string): void {
  r.title.textContent = title;
  r.bar.setAttribute('label', title);
  const percent = stage.state === 'done'
    ? 100
    : stage.total > 0 ? Math.min(100, Math.floor((stage.done / stage.total) * 100)) : 0;
  if (stage.indeterminate) {
    r.bar.setAttribute('indeterminate', '');
    r.bar.removeAttribute('value');
    r.count.textContent = '';
    return;
  }
  r.bar.removeAttribute('indeterminate');
  r.bar.setAttribute('value', String(percent));
  r.count.textContent = stage.unit === 'bytes'
    ? `${formatBytes(stage.done)} / ${formatBytes(stage.total)}`
    : `${formatNumber(stage.done)} / ${formatNumber(stage.total)}`;
}

/**
 * Step 4: the search model's download and the mail indexing, from the same index status the
 * overview uses. Nothing here blocks: the work goes on in the background.
 */
export function createIndexStep(): { root: HTMLElement; dispose(): void } {
  const root = el('div', 'wizard-index');
  const model = row();
  const mails = row();
  root.append(
    el('p', 'wizard-sub', t('wizard.index_sub')),
    model.root, mails.root,
    el('p', 'wizard-hint', t('wizard.index_note')),
  );
  let disposed = false;
  const show = (o: IndexOverview): void => {
    if (disposed) return;
    const [indexStage, modelStage] = [stages(o).find((s) => s.key === 'index')!, stages(o).find((s) => s.key === 'model')!];
    draw(model, modelStage, modelStage.state === 'done' ? modelStage.title : t('wizard.index_model'));
    draw(mails, indexStage, indexStage.title);
  };
  api.getIndexStatus().then(show, () => {
    // The next index event fills the rows.
  });
  const off = subscribe(api.onIndex(show));
  return {
    root,
    dispose() {
      disposed = true;
      off();
    },
  };
}
