// Starts the real backup-manager binary with fresh state for the browser tests.
// Binary: BM_E2E_BINARY, default ../target/debug/backup-manager (build it with the UI first).
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const dir = process.env.BM_E2E_DIR!;
const port = process.env.BM_E2E_PORT!;
const binary = process.env.BM_E2E_BINARY ?? path.resolve('../target/debug/backup-manager');

fs.rmSync(dir, { recursive: true, force: true });
for (const d of ['state', 'restore', 'repos', 'data/docs/nested', 'data/media']) {
  fs.mkdirSync(path.join(dir, d), { recursive: true });
}
fs.writeFileSync(path.join(dir, 'admin'), 'e2e-password\n', { mode: 0o600 });
fs.writeFileSync(path.join(dir, 'data/docs/readme.txt'), 'hello from the e2e test\n');
fs.writeFileSync(path.join(dir, 'data/docs/nested/report.csv'), 'a,b\n1,2\n');
fs.writeFileSync(path.join(dir, 'data/media/photo.bin'), Buffer.alloc(200_000, 7));
// A file name that is not valid UTF-8.
fs.writeFileSync(Buffer.from([...Buffer.from(path.join(dir, 'data/docs/caf')), 0xe9]), 'latin1\n');

const child = spawn(
  binary,
  [
    'serve',
    '--state-dir',
    path.join(dir, 'state'),
    '--admin-password-file',
    path.join(dir, 'admin'),
    '--restore-root',
    path.join(dir, 'restore'),
    '--listen',
    `127.0.0.1:${port}`,
    '--public-liveness',
  ],
  { stdio: 'inherit' },
);
child.on('exit', (code) => process.exit(code ?? 1));
for (const sig of ['SIGINT', 'SIGTERM'] as const) process.on(sig, () => child.kill(sig));
