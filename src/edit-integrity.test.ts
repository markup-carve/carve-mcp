import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, mkdir, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Client } from '@modelcontextprotocol/client';
import { InMemoryTransport } from '@modelcontextprotocol/client';
import { afterEach, describe, expect, it } from 'vitest';
import { getBlocks } from './blocks.js';
import { diagnoseAndFix } from './diagnostics.js';
import { TextPositions } from './engine.js';
import { directiveSpan, includeScope } from './includes.js';
import { buildReferenceGraph } from './reference-graph.js';
import { reviewWorkspace } from './project.js';
import { createServer } from './server.js';
import { replaceSource } from './splice.js';
import {
  applyReversibleStructuredAstPatch, createReversibleStructuredAstPatch, createStructuredAstPatch, lint, parse, parseForTool,
  planSemanticAstEdit, render, selectAstNodes, StrictLossError,
} from './tools.js';
import { prepareWorkspace } from './workspace.js';

function applyPatch(source: string, patch: { edits: Array<{ start: number; end: number; replacement: string }> }): string {
  const bytes = Buffer.from(source);
  const [edit] = patch.edits;
  return Buffer.concat([bytes.subarray(0, edit!.start), Buffer.from(edit!.replacement), bytes.subarray(edit!.end)]).toString('utf8');
}

const close: Array<() => Promise<unknown>> = [];
afterEach(async () => { await Promise.all(close.splice(0).map((fn) => fn())); });

async function connect(roots: string[] = []) {
  const server = await createServer({ roots });
  const client = new Client({ name: 'test', version: '1.0.0' });
  const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
  await Promise.all([server.connect(serverSide), client.connect(clientSide)]);
  close.push(() => client.close(), () => server.close());
  return client;
}

async function project(files: Record<string, string>) {
  const root = await mkdtemp(join(tmpdir(), 'carve-mcp-integrity-'));
  for (const [path, content] of Object.entries(files)) {
    await mkdir(join(root, path, '..'), { recursive: true });
    await writeFile(join(root, path), content);
  }
  return { root, workspace: await prepareWorkspace({ roots: [root] }) };
}

describe('source edits', () => {
  it('keeps U+FEFF at the start of a replacement slice', () => {
    const source = 'aXb\n';
    const plan = planSemanticAstEdit(source, { kind: 'node-type', value: 'paragraph' }, { kind: 'replace-text', text: 'a\uFEFFb' });
    expect(applyPatch(source, plan.sourcePatch)).toBe('a\uFEFFb\n');
  });

  it('writes the old heading id when the generated one changes', () => {
    const source = '= A`code`B\n\n[go](#AcodeB)\n';
    const plan = planSemanticAstEdit(source, { kind: 'node-type', value: 'heading' }, { kind: 'replace-text', text: 'A  B' });
    const edited = applyPatch(source, plan.sourcePatch);
    expect(edited).toContain('{#AcodeB}');
    expect(lint(edited).warningCount).toBe(0);
  });

  it('writes no id when the generated one stays', () => {
    const source = '= A *b*\n';
    const plan = planSemanticAstEdit(source, { kind: 'node-type', value: 'heading' }, { kind: 'replace-text', text: 'A b' });
    expect(applyPatch(source, plan.sourcePatch)).toBe('= A b\n');
  });

  it('refuses any edit that removes a definition still in use', () => {
    const node = { type: 'paragraph', children: [{ type: 'text', value: 'Changed' }] };
    expect(() => planSemanticAstEdit('Hi[^a]\n\n[^a]: Note\n', { kind: 'footnote-label', value: 'a' }, { kind: 'replace-node', node }))
      .toThrow('Cannot delete footnote “a” while references remain.');
    expect(() => planSemanticAstEdit('See [l][].\n\n[l]: /u\n', { kind: 'node-type', value: 'link_reference_definition' }, { kind: 'delete-node' }))
      .toThrow('Cannot delete link definition “l” while references remain.');
  });

  it('refuses a cell edit that realigns its column', () => {
    const cell = { kind: 'ast-path', value: '/children/0/children/0/children/0/children/0' } as const;
    const source = '|= A |= B |\n| 1 | 2 |\n';
    expect(() => replaceSource(source, cell, '={>} A ')).toThrow('realigns a whole table column');
    expect(replaceSource(source, cell, '= Z ').result).toBe('|= Z |= B |\n| 1 | 2 |\n');
  });

  it('treats only attribute lines as attributes', () => {
    const [block] = getBlocks('{#x}\n{*Hi*}\nHello', { kind: 'id', value: 'x' }).blocks;
    expect(block).toMatchObject({ start: 5, end: 17, source: '{*Hi*}\nHello' });
  });

  it('leaves a closer to the writer when it would land in an unclosed code fence', () => {
    const { fixes } = diagnoseAndFix('::: note\n\n```\nx');
    expect(fixes.every(({ applicability }) => applicability === 'writer-review')).toBe(true);
    expect(diagnoseAndFix('::: note\n\nx').fixes[0]).toMatchObject({ applicability: 'automatic' });
  });
});

describe('AST patches', () => {
  it('refuses a reversible patch whose result cannot be read back from source', () => {
    const after = parse('B\n');
    (after.children[0] as Record<string, unknown>).id = 'foo';
    const patch = createReversibleStructuredAstPatch(parse('A\n'), after);
    expect(() => applyReversibleStructuredAstPatch('A\n', patch)).toThrow('cannot be reversed');
  });

  it('compares authored metadata that is named like a source field', () => {
    const tree = (value: string) => ({ ...parse('Body\n'), metadata: { fields: { stages: { kind: 'string', value } } } });
    expect(createStructuredAstPatch(tree('old'), tree('new')).operationCount).toBe(1);
    const moved = parse('\nBody\n');
    expect(createStructuredAstPatch(parse('Body\n'), moved).operationCount).toBe(0);
  });

  it('selects nodes in metadata', () => {
    const tree = { ...parse('Body\n'), metadata: { title: [{ type: 'text', value: 'Title' }],
      fields: { note: { kind: 'inlines', value: [{ type: 'text', value: 'Deep' }] } } } };
    expect(selectAstNodes(tree, { kind: 'node-type', value: 'text' }).matches.map(({ path }) => path))
      .toEqual(['/children/0/children/0', '/metadata/title/0', '/metadata/fields/note/value/0']);
  });

  it('parses a very wide document without positions', () => {
    expect(parseForTool('a\n\n'.repeat(130_000), undefined, false).children).toHaveLength(130_000);
  }, 30_000);
});

describe('render losses', () => {
  it('fails a strict HTML render that lost content', async () => {
    const client = await connect();
    for (const sanitizeUrls of [true, false]) {
      const result = await client.callTool({ name: 'carve_render', arguments: { source: '[x](javascript:foo)', target: 'html', strictLosses: true, sanitizeUrls } });
      expect(result).toMatchObject({ isError: true, structuredContent: { totalLosses: 1, losses: [{ code: 'destination-denied' }] } });
    }
  });

  it('counts every loss and lists as many as asked', () => {
    const table = Array(105).fill('|= A | < |\n| 1 | 2 |\n').join('\n');
    const links = Array(105).fill('[x](javascript:foo)\n').join('\n');
    for (const [source, target] of [[table, 'markdown'], [links, 'html']] as const) {
      const all = render(source, target, { maxRenderLosses: 200 });
      expect([all.losses.length, all.totalLosses, all.truncated]).toEqual([105, 105, false]);
      const some = render(source, target);
      expect([some.losses.length, some.totalLosses, some.truncated]).toEqual([100, 105, true]);
    }
  });
});

describe('positions and resources', () => {
  it('gives a leading BOM no column', () => {
    expect(lint('\uFEFF[^a]').warnings[0]).toMatchObject({ line: 1, column: 1, start: 1, end: 5 });
  });

  it('keeps a lone carriage return inside its line', () => {
    expect(directiveSpan(new TextPositions('a\rb\n\n{{ missing.crv }}'), 3, 1)).toEqual({ start: 5, end: 22 });
  });

  it('reads the resource of a rule id with a slash, raw and encoded', async () => {
    const client = await connect();
    const linted = await client.callTool({ name: 'carve_lint', arguments: { source: '![](a.png)' } });
    const [{ resourceUri }] = (linted.structuredContent as { warnings: [{ resourceUri: string }] }).warnings;
    expect(resourceUri).toBe('carve://lint-rules/a11y/image-alt');
    for (const uri of [resourceUri, 'carve://lint-rules/a11y%2Fimage-alt']) {
      expect((await client.readResource({ uri })).contents).toHaveLength(1);
    }
    await expect(client.readResource({ uri: 'carve://lint-rules/no/such' })).rejects.toThrow();
  });
});

describe('workspaces', () => {
  it('reports unread includes by the path they stand for', async () => {
    const { workspace } = await project({ 'sub/part.crv': '{{ deep.crv }}\n', 'a.md': 'x\n', 'data.json': '{}\n' });
    const scope = includeScope(workspace, { includeRootIndex: 0, sourcePath: 'sub/main.crv' });
    expect(parse('{{ gone.crv }}\n\n{{ part.crv }}\n', scope).includes?.dependencies).toEqual([
      { path: 'sub/gone.crv', resolved: false }, { path: 'sub/part.crv', resolved: true }, { path: 'sub/deep.crv', resolved: false }]);
    const root = includeScope(workspace, { includeRootIndex: 0 });
    expect(parse('{{ data.json }}\n\n{{ data.json @code:json }}\n', root).includes?.dependencies).toEqual([{ path: 'data.json', resolved: true }]);
  });

  it('answers for a refused include the same whether or not the file exists', async () => {
    const { workspace } = await project({ '.env': 'x\n', 'data.json': '{}\n' });
    const scope = includeScope(workspace, { includeRootIndex: 0 });
    const rules = (path: string) => parse(`{{ ${path} }}\n`, scope).includes?.warnings.map(({ rule }) => rule);
    for (const path of ['.env', '.gone', 'data.json', 'gone.json']) expect(rules(path)).toEqual(['include-outside-root']);
    expect(rules('gone.crv')).toEqual(['include-not-found']);
  });

  it('checks a link without its query and knows files outside the scan', async () => {
    const { workspace } = await project({ 'a.crv': '[x](gone.md?lang=en) [y](z.md?lang=en)\n', 'z.md': 'x\n' });
    const review = await reviewWorkspace(workspace, 0, {});
    expect(review.projectWarnings.map(({ target }) => target)).toEqual(['gone.md?lang=en']);
    const bounded = await reviewWorkspace(workspace, 0, { limit: 1 });
    expect(bounded.projectWarnings.map(({ target }) => target)).toEqual(['gone.md?lang=en']);
  });

  it('accepts an include the workspace resolves', async () => {
    const { root, workspace } = await project({ 'a.crv': 'One\n\nTwo\n', 'part.crv': 'Part\n' });
    const replacements = new Map([['a.crv', '{{ part.crv }}\n']]);
    expect(await reviewWorkspace(workspace, 0, { strict: true, replacements })).toMatchObject({ valid: true, warningCount: 0 });
    const missing = await reviewWorkspace(workspace, 0, { strict: true, replacements: new Map([['a.crv', '{{ gone.crv }}\n']]) });
    expect(missing.ruleCounts).toEqual({ 'include-warning': 1 });
    const client = await connect([root]);
    const edit = (text: string) => client.callTool({ name: 'carve_reviewed_edit', arguments: { rootIndex: 0, path: 'a.crv', selector: { kind: 'ast-path', value: '/children/1' }, text } });
    expect((await edit('Two\n\n{{ part.crv }}')).isError).toBeFalsy();
    expect(await edit('Two\n\n{{ gone.crv }}')).toMatchObject({ isError: true });
  });

  it('resolves block anchors and abbreviations in the reference graph', async () => {
    const { workspace } = await project({ 'a.crv': '{#note}\nA.\n\n[see](#note) [b](b%20c.crv?x=1#note) [no](#gone)\n\n*[HTML]: Hyper Text\n\nHTML\n', 'b c.crv': '{#note}\nB\n' });
    const graph = await buildReferenceGraph(workspace, 0);
    expect(graph.brokenReferences.map(({ id }) => id)).toEqual(['#gone']);
    expect(graph.references.filter(({ kind }) => kind === 'abbreviation')).toMatchObject([{ id: 'HTML', resolved: true }]);
  });

  it('lists files by code point', async () => {
    const { workspace } = await project({ 'a.crv': '', 'B.crv': '', 'é.crv': '', 'z.crv': '' });
    expect((await workspace.list(0)).files).toEqual(['B.crv', 'a.crv', 'z.crv', 'é.crv']);
  });
});

describe('review of a document with includes', () => {
  it('sees a duplicate id the edit brings in from another file', async () => {
    const { root } = await project({ 'a.crv': '{#same}\nA.\n\nB.\n', 'part.crv': '{#same}\nP.\n' });
    const scope = { rootIndex: 0, root, sourcePath: 'a.crv' };
    expect(() => replaceSource('{#same}\nA.\n\nB.\n', { kind: 'ast-path', value: '/children/1' }, 'B.\n\n{{ part.crv }}', { includes: scope }))
      .toThrow(/duplicate-id \(part\.crv line/);
  });

  it('keeps a finding the included file does not report itself', async () => {
    const { workspace } = await project({ 'a.crv': '{{ part.txt }}\n', 'part.txt': '![](x.png)\n' });
    const review = await reviewWorkspace(workspace, 0, { strict: true, checkLinks: false });
    expect(review.files.flatMap(({ warnings }) => warnings.map(({ rule }) => rule))).toEqual(['a11y/image-alt']);
  });
});

describe('nested includes', () => {
  it('lists an inherited finding once, at the innermost document that has it', async () => {
    const { workspace } = await project({ 'a.crv': '{{ b.crv }}\n', 'b.crv': '{#x}\nB.\n\n{{ c.crv }}\n', 'c.crv': '{#x}\nC.\n' });
    const review = await reviewWorkspace(workspace, 0, { strict: true, checkLinks: false });
    expect(review.files.filter(({ warningCount }) => warningCount).map(({ path, warningCount }) => [path, warningCount])).toEqual([['b.crv', 1]]);
  });
});

describe('reference kinds', () => {
  it('resolves a heading reference against headings only, and refuses an encoded absolute path', async () => {
    const { workspace } = await project({ 'a.crv': '{#note}\nA.\n\n</#note> [a](%2Fa.crv)\n', '%2Fa.crv': 'x\n' });
    const graph = await buildReferenceGraph(workspace, 0);
    expect(graph.brokenReferences.map(({ id }) => id)).toEqual(['note', '%2Fa.crv']);
  });
});

describe('link destinations', () => {
  it('keeps every number sign of a fragment', async () => {
    const { workspace } = await project({ 'a.crv': '[x](b.crv#ok#bad) [y](#top#bad)\n', 'b.crv': '{#ok}\nB\n' });
    const review = await reviewWorkspace(workspace, 0, {});
    expect(review.projectWarnings.map(({ target }) => target)).toEqual(['b.crv#ok#bad']);
    const graph = await buildReferenceGraph(workspace, 0);
    expect(graph.brokenReferences.map(({ targetId }) => targetId)).toEqual(['ok#bad', 'top#bad']);
  });

  it('locates a link by line and UTF-16 column', async () => {
    const { workspace } = await project({ 'a.crv': '\u{1F41C} é\n\n\u{1F41C} [a](x.crv) [b](y.crv)\r\n[c](z.crv)\n' });
    const review = await reviewWorkspace(workspace, 0, {});
    expect(review.projectWarnings.map(({ line, column }) => [line, column])).toEqual([[3, 8], [3, 19], [4, 5]]);
  });
});

describe('loss counts', () => {
  it('reports the losses of a strict export', () => {
    expect(() => render('|= A |= < |\n| 1 | 2 |\n', 'markdown', { strictLosses: true })).toThrow(expect.objectContaining({ report: expect.objectContaining({ totalLosses: expect.any(Number), truncated: false }) }));
  });

  const links = (count: number) => '[x](javascript:a) '.repeat(count);
  it('counts and lists only render losses in a strict failure', () => {
    const source = `${'{#d}\nP.\n\n'.repeat(110)}${links(1)}\n`;
    const failure = (() => { try { render(source, 'html', { strictLosses: true }); } catch (error) { return error as StrictLossError; } return undefined; })();
    expect(failure?.report).toMatchObject({ totalLosses: 1, truncated: false, losses: [{ code: 'destination-denied' }] });
    expect(() => render(links(5), 'html', { strictLosses: true, maxRenderLosses: 1 })).toThrow(expect.objectContaining({ report: expect.objectContaining({ totalLosses: 5, truncated: true }) }));
  });
});

it('still diagnoses a document too large to take a closer', () => {
  expect(diagnoseAndFix(`::: note\n\n${'a'.repeat(999_990)}`).fixes).toMatchObject([{ applicability: 'writer-review' }]);
});

describe('shutdown', () => {
  it.each(['SIGTERM', 'SIGINT'] as const)('exits on %s while the client keeps its pipe open', async (signal) => {
    const child = spawn(process.execPath, ['dist/index.js'], { stdio: ['pipe', 'pipe', 'ignore'] });
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 't', version: '1' } } })}\n`);
    await once(child.stdout, 'data');
    const exited = once(child, 'exit');
    child.kill(signal);
    const timer = setTimeout(() => child.kill('SIGKILL'), 4000);
    const [code] = await exited;
    clearTimeout(timer);
    expect(code).toBe(0);
  });
});
