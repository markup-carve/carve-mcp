import { mkdtemp, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Client, InMemoryTransport } from '@modelcontextprotocol/client';
import { afterEach, describe, expect, it } from 'vitest';
import { sha256Text } from './blocks.js';
import { createServer } from './server.js';
import { replaceSource, SourceEditRefusal } from './splice.js';

function applyPatch(source: string, patch: { edits: Array<{ start: number; end: number; replacement: string }> }): string {
  const bytes = Buffer.from(source, 'utf8');
  const [edit] = patch.edits;
  return Buffer.concat([bytes.subarray(0, edit!.start), Buffer.from(edit!.replacement, 'utf8'), bytes.subarray(edit!.end)]).toString('utf8');
}

function refusal(run: () => unknown): SourceEditRefusal {
  try { run(); }
  catch (error) { if (error instanceof SourceEditRefusal) return error; throw error; }
  throw new Error('expected a refusal');
}

const messy = '# Title\r\n\r\nFirst\tparagraph 😀.\r\n\r\n-   one\r\n-   two\r\n\r\n> quoted é\r\n> line\r\n\r\n::: note\r\nInside.\r\n:::\r\n\r\nLast line without newline';

describe('byte-exact source replacement', () => {
  it.each([
    ['a top-level paragraph', '/children/1', 'Changed\tpara 😀 with *style*.'],
    // C2-A-053: a 0.2 list holds its items in `children`, not `items`.
    ['a list item paragraph', '/children/2/children/1/children/0', 'deux é'],
    ['a block quote paragraph', '/children/3/children/0', 'quoted again'],
    ['an admonition paragraph', '/children/4/children/0', 'Inside, edited.'],
    ['the last paragraph without a newline', '/children/5', 'Final 😀'],
  ])('replaces %s and leaves every other byte alone', (_label, path, text) => {
    const { output, result } = replaceSource(messy, { kind: 'ast-path', value: path }, text);
    const before = Buffer.from(messy, 'utf8');
    const after = Buffer.from(result, 'utf8');
    expect(after.subarray(0, output.start)).toEqual(before.subarray(0, output.start));
    expect(after.subarray(output.start + Buffer.byteLength(text))).toEqual(before.subarray(output.end));
    expect(after.subarray(output.start, output.start + Buffer.byteLength(text)).toString('utf8')).toBe(text);
    expect(applyPatch(messy, output.patch)).toBe(result);
    expect(applyPatch(result, output.undoPatch)).toBe(messy);
    expect(output).toMatchObject({ sha256: sha256Text(messy), resultSha256: sha256Text(result), lint: { introduced: [] } });
  });

  it('reports UTF-8 byte offsets, not code points or UTF-16 units', () => {
    const { output, result } = replaceSource('😀 é\n\nTarget', { kind: 'ast-path', value: '/children/1' }, 'Zïel');
    expect(output).toMatchObject({ start: 9, end: 15 });
    expect(output.undoPatch.edits[0]).toMatchObject({ start: 9, end: 14, replacement: 'Target' });
    expect(result).toBe('😀 é\n\nZïel');
  });

  it('replaces a heading section and keeps the next heading attribute line', () => {
    const source = '# A\n\nIntro\n\n## B\n\nOld body\n\nMore\n\n{#c}\n## C\n\nTail\n';
    const { result } = replaceSource(source, { kind: 'heading-id', value: 'B' }, '## B\n\nNew body', { scope: 'section' });
    expect(result).toBe('# A\n\nIntro\n\n## B\n\nNew body\n\n{#c}\n## C\n\nTail\n');
  });

  it('keeps a comment line between the attributes and the block', () => {
    const top = replaceSource('{#intro}\n%% Author note\n= Café\n', { kind: 'id', value: 'intro' }, '= New');
    expect(top.result).toBe('{#intro}\n%% Author note\n= New\n');
    const quoted = replaceSource('> {#a}\n> %% note\n> = Old\n', { kind: 'id', value: 'a' }, '> = New');
    expect(quoted.result).toBe('> {#a}\n> %% note\n> = New\n');
  });

  it('refuses a stale source, a changed node kind, and swallowed surroundings', () => {
    expect(refusal(() => replaceSource(messy, { kind: 'ast-path', value: '/children/1' }, 'x', { expectedSha256: '0'.repeat(64) })).details)
      .toMatchObject({ reason: 'stale-source', sha256: sha256Text(messy) });
    expect(refusal(() => replaceSource(messy, { kind: 'ast-path', value: '/children/1' }, '## Now a heading')).details)
      .toEqual({ reason: 'node-kind-changed', expected: 'paragraph', actual: 'heading' });
    expect(refusal(() => replaceSource(messy, { kind: 'ast-path', value: '/children/1' }, 'Para\n\n```')).details)
      .toMatchObject({ reason: 'surroundings-changed', nodeType: 'list' });
  });

  it('refuses an inline edit that splits its paragraph, but allows a trailing line break at a block end', () => {
    expect(refusal(() => replaceSource('*bold* tail', { kind: 'ast-path', value: '/children/0/children/0' }, '*new*\n\n')).details)
      .toMatchObject({ reason: 'surroundings-changed', nodeType: 'paragraph' });
    // C2-I-017: an unclosed backtick run is text in 0.2, so it no longer swallows the tail;
    // a run that finds a closer later in the paragraph still does.
    expect(replaceSource('*bold* tail', { kind: 'ast-path', value: '/children/0/children/0' }, '*new* `').result).toBe('*new* ` tail');
    expect(refusal(() => replaceSource('*bold* tail`', { kind: 'ast-path', value: '/children/0/children/0' }, '*new* `')).details)
      .toMatchObject({ reason: 'surroundings-changed', nodeType: 'text' });
    expect(replaceSource('*bold* tail', { kind: 'ast-path', value: '/children/0/children/0' }, '*new*').result).toBe('*new* tail');
    expect(refusal(() => replaceSource('*bold*\n\nTail', { kind: 'ast-path', value: '/children/0/children/0' }, '*new*\n\nExtra')).details)
      .toMatchObject({ reason: 'surroundings-changed', nodeType: 'paragraph' });
    // C2-A-053: list items sit in `children`.
    expect(refusal(() => replaceSource('- a\n- b', { kind: 'ast-path', value: '/children/0/children/0/children/0' }, 'a2\n')).details)
      .toMatchObject({ reason: 'surroundings-changed', nodeType: 'list' });
    // C2-B-192: an attribute line with a blank line after it is a text paragraph, so the
    // heading survives and the edit is refused for the new unattached-attribute finding.
    expect(refusal(() => replaceSource('Old\n\n# Next', { kind: 'ast-path', value: '/children/0' }, 'New\n\n{#changed}')).details)
      .toMatchObject({ reason: 'new-lint-findings', introduced: [{ rule: 'unattached-block-attribute', line: 3 }] });
    expect(replaceSource('- a\n- b\n\nAfter\n', { kind: 'ast-path', value: '/children/0/children/1/children/0' }, 'b2\n').result).toBe('- a\n- b2\n\n\nAfter\n');
  });

  it('refuses new lint findings but tolerates ones that were already there', () => {
    expect(refusal(() => replaceSource('Text[^a]\n\n[^a]: Note\n', { kind: 'ast-path', value: '/children/0' }, 'No reference')).details)
      .toMatchObject({ reason: 'new-lint-findings', introduced: [{ rule: 'unused-footnote-definition', line: 3 }] });
    expect(replaceSource(':::\nBody', { kind: 'node-type', value: 'paragraph' }, 'Changed').output.lint).toEqual({ introduced: [], resolved: [] });
    const fixed = replaceSource('See </#gone>.\n\n# Here', { kind: 'ast-path', value: '/children/0' }, 'See </#Here>.');
    expect(fixed.output.lint.resolved).toEqual([expect.objectContaining({ rule: expect.any(String), line: 1 })]);
  });

  it('refuses ambiguous selectors and no-op replacements', () => {
    expect(() => replaceSource(messy, { kind: 'node-type', value: 'paragraph' }, 'x')).toThrow(/matched 6 AST nodes/);
    expect(() => replaceSource(messy, { kind: 'ast-path', value: '/children/5' }, 'Last line without newline')).toThrow(/nothing would change/);
  });
});

describe('carve_replace_source over MCP', () => {
  const closeables: Array<{ close(): Promise<void> }> = [];
  afterEach(async () => Promise.all(closeables.splice(0).map((item) => item.close())));

  async function connect(options?: { roots: string[]; allowWrite?: boolean }) {
    const server = await createServer(options);
    const client = new Client({ name: 'test-client', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    closeables.push(client, server);
    await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);
    return client;
  }

  it('writes through the guarded path and undoes with the original bytes, BOM included', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    const content = '﻿# Title\r\n\r\n{#p}\r\nOld 😀 text\r\n';
    await writeFile(join(root, 'doc.crv'), content);
    const client = await connect({ roots: [root], allowWrite: true });
    const block = (await client.callTool({ name: 'carve_get_block', arguments: { rootIndex: 0, path: 'doc.crv', selector: { kind: 'id', value: 'p' } } })).structuredContent as { sha256: string; blocks: Array<{ source: string }> };
    const missingHash = await client.callTool({ name: 'carve_replace_source', arguments: { rootIndex: 0, path: 'doc.crv', selector: { kind: 'id', value: 'p' }, text: 'New', dryRun: false } });
    expect(missingHash).toMatchObject({ isError: true, structuredContent: { error: expect.stringMatching(/expectedSha256 is required/) } });
    const preview = await client.callTool({ name: 'carve_replace_source', arguments: { rootIndex: 0, path: 'doc.crv', selector: { kind: 'id', value: 'p' }, text: 'New é text' } });
    expect(preview.content).toEqual([{ type: 'text', text: 'Prepared a byte-exact replacement for the paragraph source; no file was changed.' }]);
    expect(await readFile(join(root, 'doc.crv'), 'utf8')).toBe(content);
    const written = await client.callTool({ name: 'carve_replace_source', arguments: { rootIndex: 0, path: 'doc.crv', selector: { kind: 'id', value: 'p' }, text: 'New é text', expectedSha256: block.sha256, dryRun: false } });
    expect(written.content).toEqual([{ type: 'text', text: 'Replaced the paragraph source and wrote the file.' }]);
    const after = await readFile(join(root, 'doc.crv'));
    expect(after.toString('utf8')).toBe('﻿# Title\r\n\r\n{#p}\r\nNew é text\r\n');
    const result = written.structuredContent as { resultSha256: string; write: { sha256: string } };
    expect(result.write.sha256).toBe(result.resultSha256);
    const stale = await client.callTool({ name: 'carve_replace_source', arguments: { rootIndex: 0, path: 'doc.crv', selector: { kind: 'id', value: 'p' }, text: 'Again', expectedSha256: block.sha256, dryRun: false } });
    expect(stale).toMatchObject({ isError: true, structuredContent: { reason: 'stale-source' } });
    await client.callTool({ name: 'carve_replace_source', arguments: { rootIndex: 0, path: 'doc.crv', selector: { kind: 'id', value: 'p' }, text: block.blocks[0]!.source, expectedSha256: result.resultSha256, dryRun: false } });
    expect(await readFile(join(root, 'doc.crv'), 'utf8')).toBe(content);
  });

  it('offers dryRun and the destructive annotation only when writes are allowed', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    const cases: Array<[{ roots: string[]; allowWrite?: boolean } | undefined, boolean]> = [[undefined, false], [{ roots: [root] }, false], [{ roots: [root], allowWrite: true }, true]];
    for (const [options, writes] of cases) {
      const client = await connect(options);
      const tool = (await client.listTools()).tools.find(({ name }) => name === 'carve_replace_source')!;
      expect(Object.keys(tool.inputSchema.properties ?? {}).includes('dryRun')).toBe(writes);
      expect(tool.annotations?.readOnlyHint).toBe(!writes);
    }
  });

  it('reviews cross-file references before a guarded write and returns an exact undo', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    const original = '{#summary}\nSee [guide](guide.crv#Guide).\n';
    await writeFile(join(root, 'doc.crv'), original);
    await writeFile(join(root, 'guide.crv'), '# Guide\n');
    const client = await connect({ roots: [root], allowWrite: true });
    const selector = { kind: 'id', value: 'summary' };
    const bad = await client.callTool({ name: 'carve_reviewed_edit', arguments: {
      rootIndex: 0, path: 'doc.crv', selector, text: 'See [guide](guide.crv#Gone).',
    } });
    expect(bad).toMatchObject({ isError: true, structuredContent: { reason: 'new-project-findings' } });
    expect(await readFile(join(root, 'doc.crv'), 'utf8')).toBe(original);
    const preview = await client.callTool({ name: 'carve_reviewed_edit', arguments: {
      rootIndex: 0, path: 'doc.crv', selector, text: 'See [guide](guide.crv#Guide) and more.',
    } });
    const receipt = preview.structuredContent as { sha256: string; resultSha256: string; project: { filesRead: string[]; introduced: unknown[] }; undoPatch: { edits: Array<{ start: number; end: number; replacement: string }> } };
    expect(receipt.project).toMatchObject({ filesRead: ['doc.crv', 'guide.crv'], introduced: [] });
    expect(await readFile(join(root, 'doc.crv'), 'utf8')).toBe(original);
    const applied = await client.callTool({ name: 'carve_reviewed_edit', arguments: {
      rootIndex: 0, path: 'doc.crv', selector, text: 'See [guide](guide.crv#Guide) and more.', expectedSha256: receipt.sha256, dryRun: false,
    } });
    expect(applied.isError).not.toBe(true);
    expect(applyPatch(await readFile(join(root, 'doc.crv'), 'utf8'), receipt.undoPatch)).toBe(original);
    const undoReceipt = (applied.structuredContent as { undoReceipt: string }).undoReceipt;
    expect(typeof undoReceipt).toBe('string');
    const forged = JSON.parse(undoReceipt) as { originalSha256: string };
    forged.originalSha256 = '0'.repeat(64);
    const tampered = await client.callTool({ name: 'carve_undo_reviewed_edit', arguments: { receipt: JSON.stringify(forged) } });
    expect(tampered).toMatchObject({ isError: true, structuredContent: { reason: 'invalid-receipt' } });
    const stale = await client.callTool({ name: 'carve_reviewed_edit', arguments: {
      rootIndex: 0, path: 'doc.crv', selector, text: 'Again', expectedSha256: receipt.sha256, dryRun: false,
    } });
    expect(stale).toMatchObject({ isError: true, structuredContent: { reason: 'stale-source' } });
    const undone = await client.callTool({ name: 'carve_undo_reviewed_edit', arguments: { receipt: undoReceipt } });
    expect(undone.isError).not.toBe(true);
    expect(await readFile(join(root, 'doc.crv'), 'utf8')).toBe(original);
    const repeated = await client.callTool({ name: 'carve_undo_reviewed_edit', arguments: { receipt: undoReceipt } });
    expect(repeated).toMatchObject({ isError: true, structuredContent: { reason: 'stale-undo' } });
  });

  it('keeps a BOM, escaped links, and attached attributes outside a reviewed edit', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    const original = '\uFEFF# Title\r\n\r\n\\[literal](https://example.com) \\<https://example.com>\r\n\r\n[link](https://example.com){.keep #link-id}\r\n\r\n{#edit}\r\nOld text.\r\n';
    const file = join(root, 'doc.crv');
    await writeFile(file, original);
    const client = await connect({ roots: [root], allowWrite: true });
    const args = { rootIndex: 0, path: 'doc.crv', selector: { kind: 'id', value: 'edit' }, text: 'New text.' };
    const preview = await client.callTool({ name: 'carve_reviewed_edit', arguments: args });
    expect(preview.isError).not.toBe(true);
    const result = preview.structuredContent as { sha256: string; patch: { sourceBytes: number; edits: Array<{ start: number; end: number; replacement: string }> }; undoPatch: { edits: Array<{ start: number; end: number; replacement: string }> } };
    const originalBytes = Buffer.from(original);
    expect(result.patch.sourceBytes).toBe(originalBytes.length);
    expect(await readFile(file)).toEqual(originalBytes);

    const applied = await client.callTool({ name: 'carve_reviewed_edit', arguments: { ...args, expectedSha256: result.sha256, dryRun: false } });
    expect(applied.isError).not.toBe(true);
    const after = await readFile(file);
    const edit = result.patch.edits[0]!;
    expect(after.subarray(0, edit.start)).toEqual(originalBytes.subarray(0, edit.start));
    expect(after.subarray(edit.start + Buffer.byteLength(edit.replacement))).toEqual(originalBytes.subarray(edit.end));
    expect(applyPatch(original, result.patch)).toBe(after.toString('utf8'));
    expect(applyPatch(after.toString('utf8'), result.undoPatch)).toBe(original);

    const receipt = (applied.structuredContent as { undoReceipt: string }).undoReceipt;
    const undone = await client.callTool({ name: 'carve_undo_reviewed_edit', arguments: { receipt } });
    expect(undone.isError).not.toBe(true);
    expect(await readFile(file)).toEqual(originalBytes);
  });

  it('reviews includes against proposed bytes', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'part.crv'), 'first\nsecond\n');
    await writeFile(join(root, 'index.crv'), '{{ part.crv @lines:2-2 }}\n');
    const client = await connect({ roots: [root], allowWrite: true });
    const input = { rootIndex: 0, path: 'part.crv', selector: { kind: 'node-type', value: 'paragraph' }, text: 'first' };
    const unsafe = await client.callTool({ name: 'carve_reviewed_edit', arguments: input });
    expect(unsafe).toMatchObject({ isError: true, structuredContent: { reason: 'new-project-findings' } });
    expect(await readFile(join(root, 'part.crv'), 'utf8')).toBe('first\nsecond\n');
    const safe = await client.callTool({ name: 'carve_reviewed_edit', arguments: { ...input, text: 'first\nthird' } });
    expect(safe.isError).not.toBe(true);
  });

  it('allows an edit that repairs an unresolved include', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'index.crv'), '{{ gone.crv }}\n');
    await writeFile(join(root, 'here.crv'), 'Fixed.\n');
    const client = await connect({ roots: [root], allowWrite: true });
    // C2-A-181: an unresolved include is an `include` node in 0.2, not a paragraph,
    // so the repair keeps the node kind by pointing it at a file that exists.
    const repaired = await client.callTool({ name: 'carve_reviewed_edit', arguments: {
      rootIndex: 0, path: 'index.crv', selector: { kind: 'ast-path', value: '/children/0' }, text: '{{ here.crv }}',
    } });
    expect(repaired.isError).not.toBe(true);
    expect((repaired.structuredContent as { project: { complete: boolean } }).project.complete).toBe(true);
    const sha256 = (repaired.structuredContent as { sha256: string }).sha256;
    const applied = await client.callTool({ name: 'carve_reviewed_edit', arguments: {
      rootIndex: 0, path: 'index.crv', selector: { kind: 'ast-path', value: '/children/0' }, text: '{{ here.crv }}',
      expectedSha256: sha256, dryRun: false,
    } });
    expect(applied.isError).not.toBe(true);
    const receipt = (applied.structuredContent as { undoReceipt: string }).undoReceipt;
    const undone = await client.callTool({ name: 'carve_undo_reviewed_edit', arguments: { receipt } });
    expect(undone.isError).not.toBe(true);
    expect(await readFile(join(root, 'index.crv'), 'utf8')).toBe('{{ gone.crv }}\n');
  });

  it('keeps an unrelated existing include error in the receipt', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'broken.crv'), '{{ gone.crv }}\n');
    await writeFile(join(root, 'doc.crv'), '{#p}\nOld text.\n');
    const client = await connect({ roots: [root], allowWrite: true });
    const preview = await client.callTool({ name: 'carve_reviewed_edit', arguments: {
      rootIndex: 0, path: 'doc.crv', selector: { kind: 'id', value: 'p' }, text: 'New text.',
    } });
    expect(preview.isError).not.toBe(true);
    expect((preview.structuredContent as { project: { complete: boolean; existing: Array<{ rule: string }> } }).project)
      .toMatchObject({ complete: false, existing: [expect.objectContaining({ rule: 'include-warning' })] });
  });
});
