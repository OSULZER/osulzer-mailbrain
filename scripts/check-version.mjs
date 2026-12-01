#!/usr/bin/env node
// Prüft, ob ein Release-Tag (vX.Y.Z) mit allen Versionen im Repo übereinstimmt und der
// Update-Schlüssel kein Platzhalter ist.
// Aufruf: node scripts/check-version.mjs v0.1.0

import { readFileSync } from 'node:fs';
import { join, resolve, dirname } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TAG_PATTERN = /^v\d+\.\d+\.\d+$/;

const JSON_FILES = ['src-tauri/tauri.conf.json', 'package.json'];
const CARGO_FILES = [
  'crates/core/Cargo.toml',
  'crates/backends/Cargo.toml',
  'crates/mcp/Cargo.toml',
  'src-tauri/Cargo.toml',
];

// Liest `version` aus dem [package]-Abschnitt einer Cargo.toml (nicht aus Dependencies).
function cargoPackageVersion(text, file) {
  let inPackage = false;
  for (const line of text.split(/\r?\n/)) {
    const header = line.match(/^\s*\[([^\]]+)\]\s*$/);
    if (header) {
      inPackage = header[1].trim() === 'package';
      continue;
    }
    if (inPackage) {
      const m = line.match(/^\s*version\s*=\s*"([^"]+)"/);
      if (m) return m[1];
    }
  }
  throw new Error(`${file}: keine version im [package]-Abschnitt gefunden`);
}

export function collectVersions(rootDir) {
  const versions = [];
  for (const file of JSON_FILES) {
    const json = JSON.parse(readFileSync(join(rootDir, file), 'utf8'));
    versions.push({ file, version: String(json.version) });
  }
  for (const file of CARGO_FILES) {
    const text = readFileSync(join(rootDir, file), 'utf8');
    versions.push({ file, version: cargoPackageVersion(text, file) });
  }
  return versions;
}

// Platzhalter in tauri.conf.json, solange der echte öffentliche Update-Schlüssel fehlt.
export const PUBKEY_PLACEHOLDER = 'REPLACE_WITH_UPDATER_PUBKEY';

// Ein Release mit dem Platzhalter könnte kein Update je prüfen: abbrechen.
export function pubkeyProblems(rootDir) {
  const file = 'src-tauri/tauri.conf.json';
  const conf = JSON.parse(readFileSync(join(rootDir, file), 'utf8'));
  return conf.plugins?.updater?.pubkey === PUBKEY_PLACEHOLDER
    ? [`${file}: updater pubkey is a placeholder`]
    : [];
}

export function mismatches(tag, versions) {
  if (!TAG_PATTERN.test(tag)) return ['tag must look like vX.Y.Z'];
  const expected = tag.slice(1);
  return versions
    .filter((e) => e.version !== expected)
    .map((e) => `${e.file}: ${e.version}`);
}

function main(argv) {
  const tag = argv[2];
  if (!tag) {
    console.error('usage: node scripts/check-version.mjs vX.Y.Z');
    return 1;
  }
  const rootDir = resolve(dirname(fileURLToPath(import.meta.url)), '..');
  const problems = [...mismatches(tag, collectVersions(rootDir)), ...pubkeyProblems(rootDir)];
  if (problems.length === 0) {
    console.log(`all versions match ${tag}`);
    return 0;
  }
  for (const line of problems) console.error(line);
  return 1;
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  process.exitCode = main(process.argv);
}
