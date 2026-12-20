import { readFileSync, writeFileSync, mkdtempSync, mkdirSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawnSync } from 'node:child_process';
import { workspace, sourceDigest, digest, deploymentTarget, assertDeploymentFormat } from './audit-artifacts.mjs';

const tools = process.env.YESNO_PLATFORM_TOOLS;
if (!tools) throw Error('Set YESNO_PLATFORM_TOOLS to an existing Solana platform-tools directory. This script never installs/downloads tools.');
const targetDir = process.env.YESNO_AUDIT_TARGET ? resolve(process.env.YESNO_AUDIT_TARGET) : mkdtempSync(join(tmpdir(), 'yesno-sbf-audit-'));
const before = sourceDigest();
const features = (process.env.YESNO_BUILD_FEATURES || '').split(',').filter(Boolean);
if (features.length) throw Error('The program has no optional build features; unset YESNO_BUILD_FEATURES.');
const rustc = join(tools, 'rust/bin/rustc'), cargo = join(tools, 'rust/bin/cargo');
const version = spawnSync(rustc, ['--version'], { encoding: 'utf8' });
if (version.status !== 0) throw Error('The configured Solana rustc could not run.');
const result = spawnSync(cargo, ['build', '--offline', '--locked', '--release', '--target', deploymentTarget, '--target-dir', targetDir, '--manifest-path', 'programs/yesno/Cargo.toml', ...(features.length ? ['--features', features.join(',')] : [])], {
  cwd: workspace, stdio: 'inherit', env: { ...process.env, RUSTC: rustc, CC: join(tools, 'llvm/bin/clang'), AR: join(tools, 'llvm/bin/llvm-ar') },
});
if (result.status !== 0) process.exit(result.status || 1);
if (before !== sourceDigest()) throw Error('Contract source changed while compiling; rerun the build.');
const unstripped = join(targetDir, deploymentTarget, 'release/yesno.so');
mkdirSync(join(targetDir, 'deploy'), { recursive: true });
const binary = join(targetDir, 'deploy/yesno.so');
// Match cargo-build-sbf's deployment artifact: keep execution sections, omit
// non-runtime symbols instead of paying on-chain storage rent for them.
const strip = spawnSync(join(tools, 'llvm/bin/llvm-objcopy'), ['--strip-all', unstripped, binary], { stdio: 'inherit' });
if (strip.status !== 0) throw Error('Could not strip the deployable SBF artifact.');
const bytes = readFileSync(binary);
assertDeploymentFormat(bytes);
writeFileSync(binary + '.audit.json', JSON.stringify({ sourceDigest: before, binaryDigest: digest(bytes), binaryBytes: bytes.length, stripped: true, features, target: deploymentTarget, rustc: version.stdout.trim() }, null, 2) + '\n');
console.log(`Built and fingerprinted current contract: ${binary}`);
