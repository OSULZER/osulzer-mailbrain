import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { collectVersions, mismatches, pubkeyProblems } from './check-version.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(here, '..');

const FILES = {
  'src-tauri/tauri.conf.json': (v) => JSON.stringify({ productName: 'x', version: v }, null, 2),
  'package.json': (v) => JSON.stringify({ name: 'x', version: v }, null, 2),
  'crates/core/Cargo.toml': (v) => `[package]\nname = "c"\nversion = "${v}"\n\n[dependencies]\nserde = { version = "9.9.9" }\n`,
  'crates/backends/Cargo.toml': (v) => `[package]\nname = "b"\nversion = "${v}"\n`,
  'crates/mcp/Cargo.toml': (v) => `[package]\nname = "m"\nversion = "${v}"\n`,
  'src-tauri/Cargo.toml': (v) => `[package]\nname = "t"\nversion = "${v}"\n`,
};

function makeRepo(versionFor = () => '1.2.3') {
  const dir = mkdtempSync(join(tmpdir(), 'check-version-'));
  for (const [rel, render] of Object.entries(FILES)) {
    const full = join(dir, rel);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, render(versionFor(rel)));
  }
  return dir;
}

function allAt(v) {
  return Object.keys(FILES).map((file) => ({ file, version: v }));
}

test('all_equal_passes', () => {
  assert.deepEqual(mismatches('v1.2.3', allAt('1.2.3')), []);
});

test('one_differs_is_named', () => {
  const versions = allAt('1.2.3').map((e) =>
    e.file === 'crates/mcp/Cargo.toml' ? { ...e, version: '1.2.2' } : e,
  );
  assert.deepEqual(mismatches('v1.2.3', versions), ['crates/mcp/Cargo.toml: 1.2.2']);
});

test('tag_without_v_is_rejected', () => {
  const result = mismatches('1.2.3', allAt('1.2.3'));
  assert.ok(result.includes('tag must look like vX.Y.Z'), JSON.stringify(result));
});

test('collects_all_six_files', () => {
  const versions = collectVersions(repoRoot);
  assert.equal(versions.length, 6);
  assert.deepEqual(
    versions.map((e) => e.file).sort(),
    Object.keys(FILES).sort(),
  );
  const expected = JSON.parse(readFileSync(join(repoRoot, 'package.json'), 'utf8')).version;
  for (const e of versions) assert.equal(e.version, expected, e.file);
});

test('cargo_version_is_read_from_package_section_only', () => {
  const dir = makeRepo((rel) => (rel === 'crates/core/Cargo.toml' ? '4.5.6' : '1.2.3'));
  try {
    const core = collectVersions(dir).find((e) => e.file === 'crates/core/Cargo.toml');
    assert.equal(core.version, '4.5.6');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

function writeConf(updater) {
  const dir = mkdtempSync(join(tmpdir(), 'check-pubkey-'));
  mkdirSync(join(dir, 'src-tauri'), { recursive: true });
  const conf = { version: '1.2.3', plugins: updater ? { updater } : undefined };
  writeFileSync(join(dir, 'src-tauri/tauri.conf.json'), JSON.stringify(conf));
  return dir;
}

test('placeholder_pubkey_is_rejected', () => {
  const dir = writeConf({ pubkey: 'REPLACE_WITH_UPDATER_PUBKEY' });
  try {
    assert.deepEqual(pubkeyProblems(dir), [
      'src-tauri/tauri.conf.json: updater pubkey is a placeholder',
    ]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('real_pubkey_passes', () => {
  const dir = writeConf({ pubkey: 'dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk=' });
  try {
    assert.deepEqual(pubkeyProblems(dir), []);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
