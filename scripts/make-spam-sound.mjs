#!/usr/bin/env node
// Writes src-tauri/sounds/spam.wav, the sound played when the spam filter moved mail: two short
// falling sine tones, about 0.25 s in all, 44.1 kHz mono 16 bit, each faded in and out, peak at
// 30 % of full scale. The generated file is committed; run this only to change the sound.
// Usage: node scripts/make-spam-sound.mjs

import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const RATE = 44100;
const PEAK = 0.3;
const FADE = 0.012;
// [frequency in Hz, seconds]; a frequency of 0 is silence. The second tone is lower.
const PARTS = [
  [880, 0.11],
  [0, 0.03],
  [660, 0.11],
];

function samples() {
  const out = [];
  for (const [freq, secs] of PARTS) {
    const n = Math.round(secs * RATE);
    const fade = Math.round(FADE * RATE);
    for (let i = 0; i < n; i++) {
      if (freq === 0) {
        out.push(0);
        continue;
      }
      const envelope = Math.min(1, i / fade, (n - 1 - i) / fade);
      out.push(PEAK * envelope * Math.sin((2 * Math.PI * freq * i) / RATE));
    }
  }
  return out;
}

function wav(data) {
  const bytes = data.length * 2;
  const buf = Buffer.alloc(44 + bytes);
  buf.write('RIFF', 0, 'ascii');
  buf.writeUInt32LE(36 + bytes, 4);
  buf.write('WAVE', 8, 'ascii');
  buf.write('fmt ', 12, 'ascii');
  buf.writeUInt32LE(16, 16); // fmt chunk size
  buf.writeUInt16LE(1, 20); // PCM
  buf.writeUInt16LE(1, 22); // mono
  buf.writeUInt32LE(RATE, 24);
  buf.writeUInt32LE(RATE * 2, 28); // byte rate
  buf.writeUInt16LE(2, 32); // block align
  buf.writeUInt16LE(16, 34); // bits per sample
  buf.write('data', 36, 'ascii');
  buf.writeUInt32LE(bytes, 40);
  data.forEach((s, i) => buf.writeInt16LE(Math.round(s * 32767), 44 + i * 2));
  return buf;
}

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const target = join(root, 'src-tauri', 'sounds', 'spam.wav');
mkdirSync(dirname(target), { recursive: true });
writeFileSync(target, wav(samples()));
console.log(`wrote ${target}`);
