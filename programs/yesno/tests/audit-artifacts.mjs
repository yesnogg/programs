import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
export const workspace = fileURLToPath(new URL('../../../', import.meta.url));
export const deploymentTarget = 'sbpfv3-solana-solana';
export function assertDeploymentFormat(bytes) {
  assert.ok(bytes.length >= 64 && bytes.readUInt32LE(0) === 0x464c457f && bytes.readUInt32LE(48) === 3,
    'Expected a Solana SBPFv3 ELF. Rebuild with the explicit v3 target.');
}
export const digest = value => createHash('sha256').update(value).digest('hex');
export function sourceDigest() {
  const files = ['Cargo.toml', 'Cargo.lock', 'programs/yesno/Cargo.toml'];
  function visit(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) visit(path);
      else if (entry.name.endsWith('.rs')) files.push(relative(workspace, path));
    }
  }
  visit(join(workspace, 'programs/yesno/src'));
  return digest(JSON.stringify(files.sort().map(path => [path, digest(readFileSync(join(workspace, path)))])));
}
export function assertCurrentArtifact(binary) {
  let manifest;
  try { manifest = JSON.parse(readFileSync(binary + '.audit.json', 'utf8')); }
  catch { throw Error('Build the current source with build-sbf-audit.mjs before running the SVM audit. The build manifest is missing.'); }
  assert.equal(manifest.sourceDigest, sourceDigest(), 'Contract source/lockfile changed after the SBF build; rebuild before auditing.');
  const bytes = readFileSync(binary);
  assert.equal(manifest.binaryDigest, digest(bytes), 'SBF binary does not match its build manifest.');
  assert.equal(manifest.target, deploymentTarget);
  assertDeploymentFormat(bytes);
  return manifest;
}
