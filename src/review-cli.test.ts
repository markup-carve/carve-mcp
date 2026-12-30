import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const cli = fileURLToPath(new URL('../dist/review-cli.js', import.meta.url));
const { version } = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')) as { version: string };
const run = (...args: string[]) => spawnSync(process.execPath, [cli, ...args], { encoding: 'utf8' });

describe('carve-mcp-review help and version', () => {
  it.each(['-h', '--help'])('prints the usage for %s', (flag) => {
    expect(run(flag)).toMatchObject({ status: 0, stderr: '', stdout: expect.stringMatching(/^Usage: carve-mcp-review --root DIR/) });
  });
  it.each(['-V', '--version'])('prints the version for %s', (flag) => {
    expect(run(flag)).toMatchObject({ status: 0, stderr: '', stdout: `carve-mcp-review ${version}\n` });
  });
  it('refuses a help flag beside other arguments', () => {
    expect(run('--help', '--strict')).toMatchObject({ status: 2, stdout: '', stderr: expect.stringContaining('Usage:') });
  });
});
