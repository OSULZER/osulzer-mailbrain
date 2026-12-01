import { describe, expect, test } from 'vitest';
import type { IndexOverview } from './api';
import { rate, remaining, stages } from './progress';

const MB = 1024 ** 2;
const ov = (
  index: Partial<IndexOverview['index']> = {},
  over: Partial<IndexOverview> = {},
  modelBytes = 0,
): IndexOverview => ({
  index: { messages: 100, indexed: 100, pending_index: 0, failed_index: 0, pending_embed: 0, failed_embed: 0, ...index },
  model_state: 'ready',
  mcp_url: null, mcp_error: null, stdio_path: null, vectors_error: null,
  storage: { db_bytes: 0, vectors_bytes: 0, model_bytes: modelBytes, attachment_cache_bytes: 0 },
  model_expected_bytes: 500 * MB,
  compute: { device: 'CPU', threads: 8, logical_cpus: 16 },
  usage: { memory_bytes: 0, cpu_percent: 0 },
  ...over,
});
const by = (o: IndexOverview, key: string) => stages(o).find((s) => s.key === key)!;

describe('stages: index', () => {
  test('active while mails are pending', () => {
    const s = by(ov({ messages: 100, indexed: 40, pending_index: 60 }), 'index');
    expect(s).toMatchObject({ title: 'Mails durchsuchbar machen', state: 'active', done: 40, total: 100, unit: 'mails', note: null });
  });
  test('done when nothing is pending and there are mails', () => {
    expect(by(ov(), 'index').state).toBe('done');
  });
  test('waiting without mails', () => {
    expect(by(ov({ messages: 0, indexed: 0 }), 'index').state).toBe('waiting');
  });
  test('failed note', () => {
    expect(by(ov({ failed_index: 3 }), 'index').note).toBe('3 Mails konnten nicht gelesen werden');
    expect(by(ov({ failed_index: 1 }), 'index').note).toBe('1 Mail konnte nicht gelesen werden');
  });
});

describe('stages: model', () => {
  test('ready and unloaded are done with the ready title', () => {
    for (const m of ['ready', 'unloaded'] as const) {
      const s = by(ov({}, { model_state: m }, 500 * MB), 'model');
      expect(s).toMatchObject({ state: 'done', title: 'Sprachmodell bereit', unit: 'bytes', done: 500 * MB, total: 500 * MB });
    }
  });
  test('failed is an error with a note', () => {
    const s = by(ov({}, { model_state: 'failed' }), 'model');
    expect(s.state).toBe('error');
    expect(s.note).toBe('Sprachmodell konnte nicht geladen werden. Die Volltextsuche funktioniert weiter.');
  });
  test('loading is active with the title to download', () => {
    const s = by(ov({}, { model_state: 'loading' }, 100 * MB), 'model');
    expect(s).toMatchObject({ state: 'active', title: 'Sprachmodell herunterladen', done: 100 * MB, total: 500 * MB });
  });
  test('missing with bytes is active', () => {
    expect(by(ov({}, { model_state: 'missing' }, 1), 'model').state).toBe('active');
  });
  test('done is capped at 99 percent of the total', () => {
    const s = by(ov({}, { model_state: 'loading' }, 600 * MB), 'model');
    expect(s.done).toBe(Math.floor(500 * MB * 0.99));
  });
  test('missing without bytes waits', () => {
    const s = by(ov({}, { model_state: 'missing' }, 0), 'model');
    expect(s.state).toBe('waiting');
    expect(s.note).toBe('wird beim ersten Bedarf geladen');
  });
});

describe('stages: semantic', () => {
  test('active while embeddings are pending and the model is ready', () => {
    const s = by(ov({ indexed: 100, pending_embed: 30, failed_embed: 10 }), 'semantic');
    expect(s).toMatchObject({ title: 'Semantische Suche aufbauen', state: 'active', done: 60, total: 100, unit: 'mails' });
  });
  test('waits for the model', () => {
    const s = by(ov({ pending_embed: 30 }, { model_state: 'loading' }), 'semantic');
    expect(s.state).toBe('waiting');
    expect(s.note).toBe('wartet auf das Sprachmodell');
  });
  test('unloaded model does not block', () => {
    expect(by(ov({ pending_embed: 30 }, { model_state: 'unloaded' }), 'semantic').state).toBe('active');
  });
  test('done when nothing is pending', () => {
    expect(by(ov(), 'semantic').state).toBe('done');
  });
  test('done never negative', () => {
    expect(by(ov({ indexed: 5, pending_embed: 20, failed_embed: 20 }), 'semantic').done).toBe(0);
  });
  test('failed note', () => {
    expect(by(ov({ failed_embed: 4 }), 'semantic').note).toBe('4 Mails ohne semantische Suche (Fehler)');
    expect(by(ov({ failed_embed: 1 }), 'semantic').note).toBe('1 Mail ohne semantische Suche (Fehler)');
  });
});

describe('rate', () => {
  test('null cases', () => {
    expect(rate([], 0)).toBeNull();
    expect(rate([{ t: 0, done: 0 }], 0)).toBeNull();
    expect(rate([{ t: 0, done: 0 }, { t: 5000, done: 10 }], 5000)).toBeNull();
    expect(rate([{ t: 0, done: 10 }, { t: 20000, done: 10 }], 20000)).toBeNull();
  });
  test('items per second', () => {
    expect(rate([{ t: 0, done: 0 }, { t: 60000, done: 120 }], 60000)).toBe(2);
  });
  test('samples older than 60 s are ignored', () => {
    const samples = [{ t: 0, done: 0 }, { t: 70000, done: 1000 }, { t: 100000, done: 1060 }];
    expect(rate(samples, 100000)).toBe(2);
  });
});

describe('remaining', () => {
  test('formats', () => {
    expect(remaining(0, 480, 2)).toBe('ca. 4 Min.');
    expect(remaining(0, 100, 2)).toBe('weniger als 1 Min.');
    expect(remaining(0, 9600, 2)).toBe('ca. 1 Std. 20 Min.');
    expect(remaining(0, 7200, 2)).toBe('ca. 1 Std.');
    expect(remaining(0, 130, 1)).toBe('ca. 3 Min.');
  });
  test('null without a rate', () => {
    expect(remaining(0, 100, null)).toBeNull();
  });
});

describe('review fixes: stages while mails are still arriving', () => {
  test('headers synced, text still coming: index stays active', () => {
    const s = by(ov({ messages: 31200, indexed: 2000, pending_index: 0 }), 'index');
    expect(s.state).toBe('active');
  });
  test('failed mails count as handled', () => {
    expect(by(ov({ messages: 100, indexed: 98, failed_index: 2 }), 'index').state).toBe('done');
  });
  test('embedding caught up while indexing: semantic stays active', () => {
    const o = ov({ messages: 1000, indexed: 200, pending_index: 0, pending_embed: 0 });
    expect(by(o, 'semantic').state).toBe('active');
  });
  test('everything handled: both done', () => {
    const o = ov();
    expect(by(o, 'index').state).toBe('done');
    expect(by(o, 'semantic').state).toBe('done');
  });
  test('semantic is not done while embeddings are pending', () => {
    expect(by(ov({ pending_embed: 5 }), 'semantic').state).toBe('active');
  });
});

describe('review fixes: model row', () => {
  test('loading from disk: title, no count, indeterminate', () => {
    const s = by(ov({}, { model_state: 'loading' }, 500 * MB), 'model');
    expect(s).toMatchObject({ title: 'Sprachmodell wird geladen', state: 'active', indeterminate: true });
  });
  test('downloading is determinate', () => {
    expect(by(ov({}, { model_state: 'loading' }, 100 * MB), 'model').indeterminate).toBe(false);
  });
  test('failed model with pending embeddings: semantic note, waiting', () => {
    const s = by(ov({ pending_embed: 10 }, { model_state: 'failed' }), 'semantic');
    expect(s.state).toBe('waiting');
    expect(s.note).toBe('nicht möglich, Sprachmodell fehlt');
  });
});
