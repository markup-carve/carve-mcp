import { describe, expect, it } from 'vitest';
import { HELP, informationalOutput, parseArgs } from './args.js';

describe('workspace CLI', () => {
  it('parses roots and defaults', () => expect(parseArgs(['--root=/tmp/project', '--allow-write'])).toEqual({
    roots: ['/tmp/project'], allowWrite: true, http: false, host: '127.0.0.1', port: 3000, toolProfile: 'all', config: undefined,
  }));
  it('accepts a project configuration path', () => expect(parseArgs(['--config', './carve-mcp.json'])).toMatchObject({ config: './carve-mcp.json' }));
  it('parses HTTP configuration', () => expect(parseArgs(['--http', '--host', '0.0.0.0', '--port', '8080'])).toMatchObject({ http: true, host: '0.0.0.0', port: 8080 }));
  it('parses tool profiles', () => expect(parseArgs(['--tool-profile=review'])).toMatchObject({ toolProfile: 'review' }));
  it('rejects missing, relative, and rootless write options', () => {
    expect(() => parseArgs(['--root', '--allow-write'])).toThrow(/requires/);
    expect(() => parseArgs(['--root', 'relative'])).toThrow(/absolute/);
    expect(() => parseArgs(['--config='])).toThrow(/requires/);
    expect(() => parseArgs(['--tool-profile', 'unknown'])).toThrow(/review, convert, structure, workspace, all/);
  });
});

describe('help and version', () => {
  it.each(['-h', '--help'])('answers %s with the usage text', (flag) => expect(informationalOutput([flag], '1.2.3')).toBe(HELP));
  it.each(['-V', '--version'])('answers %s with the version', (flag) => expect(informationalOutput([flag], '1.2.3')).toBe('carve-mcp 1.2.3'));
  it('leaves every other argument list to parseArgs', () => {
    expect(informationalOutput([], '1.2.3')).toBeUndefined();
    expect(informationalOutput(['--http'], '1.2.3')).toBeUndefined();
    expect(informationalOutput(['--help', '--http'], '1.2.3')).toBeUndefined();
    expect(() => parseArgs(['--help', '--http'])).toThrow(/Unknown argument: --help/);
  });
  it('names every option parseArgs accepts', () => {
    for (const option of ['--config', '--root', '--allow-write', '--tool-profile', '--http', '--host', '--port']) expect(HELP).toContain(option);
  });
});
