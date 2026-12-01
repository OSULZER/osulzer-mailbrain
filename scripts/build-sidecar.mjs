// Builds the stdio bridge for one target and puts it where Tauri's `externalBin` expects it:
//   node scripts/build-sidecar.mjs <target-triple> [extra cargo args, e.g. -j 6]
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const [triple, ...extra] = process.argv.slice(2);
if (!triple) {
  console.error('usage: node scripts/build-sidecar.mjs <target-triple> [cargo args]');
  process.exit(2);
}

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const build = spawnSync(
  'cargo',
  ['build', '--release', '-p', 'mailbrain-mcp', '--bin', 'mailbrain-mcp-stdio', '--target', triple, ...extra],
  { cwd: root, stdio: 'inherit' },
);
if (build.error) console.error(`could not run cargo: ${build.error.message}`);
if (build.status !== 0) process.exit(build.status ?? 1);

const ext = triple.includes('windows') ? '.exe' : '';
const from = join(root, 'target', triple, 'release', `mailbrain-mcp-stdio${ext}`);
const dir = join(root, 'src-tauri', 'binaries');
const to = join(dir, `mailbrain-mcp-stdio-${triple}${ext}`);
mkdirSync(dir, { recursive: true });
copyFileSync(from, to);
console.log(`sidecar: ${to}`);
