#!/usr/bin/env node
// bitx's npm entry: run the native binary of this platform's package (installed through optionalDependencies,
// npm picks the one matching os/cpu - no install scripts). Exit code and signals pass through.
'use strict';
const { spawnSync } = require('child_process');
const path = require('path');

const PLATFORMS = {
  'darwin-arm64': 'darwin-arm64',
  'darwin-x64': 'darwin-x64',
  'linux-x64': 'linux-x64',
  'linux-arm64': 'linux-arm64',
  'win32-x64': 'win32-x64',
};

function binaryPath() {
  if (process.env.BITX_BINARY) return process.env.BITX_BINARY;
  const key = PLATFORMS[`${process.platform}-${process.arch}`];
  if (!key) {
    throw new Error(`bitx has no build for ${process.platform}-${process.arch} yet`);
  }
  const pkg = `${require('../package.json').name}-${key}`;
  const exe = process.platform === 'win32' ? 'bitx.exe' : 'bitx';
  try {
    return path.join(path.dirname(require.resolve(`${pkg}/package.json`)), 'bin', exe);
  } catch {
    throw new Error(`${pkg} isn't installed: reinstall without --no-optional (npm installs the binary for your platform as an optional dependency)`);
  }
}

let bin;
try {
  bin = binaryPath();
} catch (e) {
  process.stderr.write(`error: ${e.message}\n`);
  process.exit(1);
}
// the name it was run as, which bitx spells the commands it suggests with: `bit` where `bitx link --as bit` linked it
// (npm's bin entries are symlinks on Unix, so this file's path as run ends in `bit`), else `bitx`. One set already
// wins: the Windows `bit.cmd` that `bitx link --as bit` writes sets it, since npm's `.cmd` shims run this file by its
// own path, which says bitx there.
const env = { ...process.env };
const invoked = path.basename(process.argv[1] || '').replace(/\.(js|cmd|exe)$/i, '');
if (!env.BITX_INVOKED_AS && (invoked === 'bit' || invoked === 'bitx')) env.BITX_INVOKED_AS = invoked;
const r = spawnSync(bin, process.argv.slice(2), { stdio: 'inherit', windowsHide: false, env });
if (r.error) {
  process.stderr.write(`error: running ${bin}: ${r.error.message}\n`);
  process.exit(1);
}
if (r.signal) process.kill(process.pid, r.signal);
process.exit(r.status === null ? 1 : r.status);
