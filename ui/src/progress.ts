import type { IndexOverview } from './api';
import { mailCount } from './format';
import { plural, t } from './i18n';

export type StageState = 'active' | 'waiting' | 'done' | 'error';

export interface Stage {
  key: 'index' | 'model' | 'semantic';
  title: string;
  state: StageState;
  done: number;
  total: number;
  unit: 'mails' | 'bytes';
  note: string | null;
  /** Progress is unknown (the model is loading from disk): no count, no bar value. */
  indeterminate: boolean;
}

function indexStage(o: IndexOverview): Stage {
  const { messages, indexed, pending_index, failed_index } = o.index;
  // Right after the headers sync the queue is empty although the texts are still coming.
  const working = pending_index > 0 || indexed + failed_index < messages;
  const state: StageState = working ? 'active' : messages > 0 ? 'done' : 'waiting';
  return {
    key: 'index', title: t('progress.index_title'), state, done: indexed, total: messages, unit: 'mails',
    indeterminate: false,
    note: failed_index > 0
      ? plural('progress.index_failed', failed_index)
      : null,
  };
}

function modelStage(o: IndexOverview): Stage {
  const total = o.model_expected_bytes;
  const bytes = o.storage.model_bytes;
  const stage = (title: string, state: StageState, done: number, note: string | null): Stage =>
    ({ key: 'model', title, state, done, total, unit: 'bytes', note, indeterminate: false });
  const title = t('progress.model_download');
  switch (o.model_state) {
    case 'ready':
    case 'unloaded':
      return stage(t('progress.model_ready'), 'done', bytes, null);
    case 'failed':
      return stage(
        title, 'error', bytes,
        t('progress.model_failed'),
      );
    case 'loading':
      // Everything is on disk: the model is only being read into memory.
      if (bytes >= total) return { ...stage(t('progress.model_loading'), 'active', Math.floor(total * 0.99), null), indeterminate: true };
      return stage(title, 'active', Math.min(bytes, Math.floor(total * 0.99)), null);
    case 'missing':
      return bytes > 0
        ? stage(title, 'active', Math.min(bytes, Math.floor(total * 0.99)), null)
        : stage(title, 'waiting', 0, t('progress.model_on_demand'));
  }
}

function semanticStage(o: IndexOverview, indexState: StageState): Stage {
  const { messages, indexed, pending_embed, failed_embed } = o.index;
  const modelReady = o.model_state === 'ready' || o.model_state === 'unloaded';
  let state: StageState;
  let waitNote: string | null = null;
  if (pending_embed > 0 && !modelReady) {
    state = 'waiting';
    waitNote = o.model_state === 'failed' ? t('progress.semantic_impossible') : t('progress.semantic_waiting');
  } else if (pending_embed > 0 || indexState === 'active') {
    // While mails are still being indexed, more embedding work is coming.
    state = 'active';
  } else {
    state = messages > 0 ? 'done' : 'waiting';
  }
  const failedNote =
    failed_embed > 0 ? t('progress.semantic_failed', { count: mailCount(failed_embed) }) : null;
  return {
    key: 'semantic', title: t('progress.semantic_title'), state,
    done: Math.max(0, indexed - pending_embed - failed_embed), total: messages, unit: 'mails',
    note: waitNote ?? failedNote, indeterminate: false,
  };
}

export function stages(o: IndexOverview): Stage[] {
  const index = indexStage(o);
  return [index, modelStage(o), semanticStage(o, index.state)];
}

export interface Sample {
  /** Milliseconds. */
  t: number;
  done: number;
}

const WINDOW_MS = 60_000;
const MIN_SPAN_MS = 10_000;

/** Items per second over the samples of the last 60 s; null with fewer than 2 samples or a span < 10 s or no progress. */
export function rate(samples: Sample[], now: number): number | null {
  const recent = samples.filter((s) => s.t >= now - WINDOW_MS);
  if (recent.length < 2) return null;
  const first = recent[0]!;
  const last = recent[recent.length - 1]!;
  const span = last.t - first.t;
  if (span < MIN_SPAN_MS || last.done <= first.done) return null;
  return (last.done - first.done) / (span / 1000);
}

/** "ca. 4 Min." · "ca. 1 Std. 20 Min." · "weniger als 1 Min."; null when rate is null. */
export function remaining(done: number, total: number, perSecond: number | null): string | null {
  if (perSecond === null || perSecond <= 0) return null;
  const seconds = Math.max(0, total - done) / perSecond;
  if (seconds < 60) return t('progress.eta_under_minute');
  const minutes = Math.ceil(seconds / 60);
  if (minutes < 60) return t('progress.eta_minutes', { n: minutes });
  const h = Math.floor(minutes / 60);
  const m = minutes % 60;
  return m === 0 ? t('progress.eta_hours', { h }) : t('progress.eta_hours_minutes', { h, m });
}
