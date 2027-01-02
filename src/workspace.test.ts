import { mkdtemp, mkdir, readFile, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { prepareWorkspace } from './workspace.js';
import { reviewWorkspace } from './project.js';
import { buildReferenceGraph } from './reference-graph.js';

describe('workspace operations', () => {
  it('reads and atomically writes with dry runs and stale-write protection', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'doc.crv'), '# Old');
    const workspace = await prepareWorkspace({ roots: [root], allowWrite: true });
    const read = await workspace.read(0, 'doc.crv');
    expect(read.content).toBe('# Old');
    expect((await workspace.write(0, 'doc.crv', '# New', read.sha256, true)).dryRun).toBe(true);
    expect(await readFile(join(root, 'doc.crv'), 'utf8')).toBe('# Old');
    await workspace.write(0, 'doc.crv', '# New', read.sha256, false);
    await expect(workspace.write(0, 'doc.crv', '# Stale', read.sha256, false)).rejects.toThrow(/changed/);
  });

  it('rejects traversal, symlink escapes, binary data, and disabled writes', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    const outside = await mkdtemp(join(tmpdir(), 'carve-mcp-outside-'));
    await writeFile(join(outside, 'secret.crv'), 'secret');
    await symlink(join(outside, 'secret.crv'), join(root, 'link.crv'));
    await writeFile(join(root, 'binary.crv'), Buffer.from([0, 1]));
    await mkdir(join(root, 'vendor'));
    await writeFile(join(root, 'vendor', 'dependency.crv'), '# Dependency');
    const workspace = await prepareWorkspace({ roots: [root] });
    await expect(workspace.read(0, '../secret.crv')).rejects.toThrow(/escapes/);
    await expect(workspace.read(0, 'link.crv')).rejects.toThrow(/escapes/);
    await expect(workspace.read(0, 'binary.crv')).rejects.toThrow(/Binary/);
    await expect(workspace.read(0, 'vendor/dependency.crv')).rejects.toThrow(/dependency/);
    await expect(workspace.write(0, 'new.crv', '# New')).rejects.toThrow(/disabled/);
  });

  it('discovers bounded documents and reviews Carve and local links', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await mkdir(join(root, 'docs'));
    await mkdir(join(root, '.hidden'));
    await writeFile(join(root, 'index.crv'), '# Home\n\n[good](docs/guide.crv#Guide)\n[bad](docs/missing.crv)\n[anchor](docs/guide.crv#Missing)\n[binary](notes.txt)\n\n```md\n[example](not-real.crv)\n```');
    await writeFile(join(root, 'docs', 'guide.crv'), '# Guide');
    await writeFile(join(root, 'notes.txt'), Buffer.from([0, 1]));
    await writeFile(join(root, '.hidden', 'secret.crv'), '# Secret');
    const workspace = await prepareWorkspace({ roots: [root] });
    expect(await workspace.list(0)).toMatchObject({ files: ['docs/guide.crv', 'index.crv', 'notes.txt'], truncated: false });
    const review = await reviewWorkspace(workspace, 0);
    expect(review.filesChecked).toBe(2);
    expect(review.projectWarnings.map((warning) => warning.rule)).toEqual(['missing-local-file', 'broken-local-anchor', 'unreadable-document']);
  });

  it('can disable project link checks without disabling Carve linting', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'index.crv'), '[missing](gone.crv)\n:::');
    const workspace = await prepareWorkspace({ roots: [root] });
    const review = await reviewWorkspace(workspace, 0, { checkLinks: false });
    expect(review.files[0].warningCount).toBeGreaterThan(0);
    expect(review.projectWarnings).toEqual([]);
  });

  it('applies review exclusions and can disable only anchor checks', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await mkdir(join(root, 'archive'));
    await writeFile(join(root, 'index.crv'), '[missing](gone.crv)\n[anchor](guide.crv#Gone)');
    await writeFile(join(root, 'guide.crv'), '# Guide');
    await writeFile(join(root, 'archive', 'old.crv'), '# Old');
    const workspace = await prepareWorkspace({ roots: [root], review: { exclude: ['archive'] } });
    expect((await workspace.list(0)).files).toEqual(['guide.crv', 'index.crv']);
    const review = await reviewWorkspace(workspace, 0, { checkAnchors: false });
    expect(review.projectWarnings.map(({ rule }) => rule)).toEqual(['missing-local-file']);
  });

  // The heading-id walk is keyed by field name, so a field it does not name
  // hides every heading under it and the anchor check calls a live link broken.
  it('finds heading anchors in every field the AST schema puts nodes in', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'guide.crv'), [
      '# Top',
      '',
      '- # In A List',
      '',
      '|= x |',
      '| y |',
      '',
      '::: note',
      '# In A Note',
      ':::',
      '',
      '> # In A Quote',
      '^ Caption',
      '',
    ].join('\n'));
    await writeFile(join(root, 'index.crv'), [
      '[top](guide.crv#Top)',
      '[list](guide.crv#In-A-List)',
      '[note](guide.crv#In-A-Note)',
      '[quote](guide.crv#In-A-Quote)',
      '[gone](guide.crv#not-a-heading)',
      '[case](guide.crv#top)',
    ].join('\n'));
    const workspace = await prepareWorkspace({ roots: [root] });
    const review = await reviewWorkspace(workspace, 0);
    const broken = review.projectWarnings.filter(({ rule }) => rule === 'broken-local-anchor');
    // Ids compare exactly: `#top` does not reach the heading `{#Top}`.
    expect(broken.map(({ target }) => target)).toEqual(['guide.crv#not-a-heading', 'guide.crv#top']);
  });

  it('builds a cross-document semantic reference graph', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await mkdir(join(root, 'docs'));
    await writeFile(join(root, 'index.crv'), '# Home\n\n[guide](docs/guide.crv#Guide)\n[bad anchor](docs/guide.crv#Gone)\n[missing](gone.crv)\n\nSee </#Home>.\n\n[^used]: Used\n[^orphan]: Orphan\n\nUsed[^used].');
    await writeFile(join(root, 'docs', 'guide.crv'), '# Guide\n\n![logo](logo.png)');
    const graph = await buildReferenceGraph(await prepareWorkspace({ roots: [root] }), 0);
    expect(graph.counts).toEqual({ definitions: 4, references: 6, broken: 2, orphans: 1 });
    expect(graph.brokenReferences.map(({ id }) => id)).toEqual(['docs/guide.crv#Gone', 'gone.crv']);
    expect(graph.orphans).toEqual([expect.objectContaining({ kind: 'footnote', id: 'orphan' })]);
  });

  it('resolves links to footnotes and their references by the rendered ids', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    // The heading takes `fn1`, so the first note is `fn1-2`; the second reference to it is `fnref1-2`.
    await writeFile(join(root, 'book.crv'), 'Cost[^a] and[^a] more ^[inline].\n\n= fn1\n\n[^a]: Includes tax.\n\n[^unused]: Never.\n');
    await writeFile(join(root, 'index.crv'),
      ['fn1', 'fn1-2', 'fnref1', 'fnref1-2', 'fn2', 'fn3', 'a'].map((id) => `[x](book.crv#${id})`).join('\n'));
    const workspace = await prepareWorkspace({ roots: [root] });
    await writeFile(join(root, 'guide.djot'), 'Text[^a].\n\n[^a]: Note.\n');
    await writeFile(join(root, 'guide.md'), 'Text ^[inline].\n');
    await writeFile(join(root, 'other.crv'), '[x](guide.djot#fn1) [x](guide.djot#fnref1) [x](guide.md#fn1)\n');
    await writeFile(join(root, 'escaped.crv'), 'Cost[^a]{id="fnrefA&B"}.\n\n[^a]: Tax.\n\n[x](escaped.crv#fnrefA%26B) [x](escaped.crv#fnrefA%26amp%3BB)\n');
    const gone = ['escaped.crv#fnrefA%26amp%3BB', 'book.crv#fn3', 'book.crv#a'];
    for (const strict of [false, true]) {
      const review = await reviewWorkspace(workspace, 0, { strict });
      expect(review.projectWarnings.filter(({ rule }) => rule === 'broken-local-anchor').map(({ target }) => target)).toEqual([...gone, 'guide.md#fn1']);
    }
    expect((await buildReferenceGraph(workspace, 0)).brokenReferences.map(({ id }) => id)).toEqual(gone);
  });

  it.each([
    ['reference', 'Text[^a].\n\n[^a]: Note.\n', true],
    ['reference after superscript', 'Area in m^2^[^a].\n\n[^a]: Units.\n', true],
    ['reference without definition', 'Text[^a].\n', true],
    ['reference in a definition', '[^a]: See[^b].\n', true],
    ['unspaced colon', '[^a]:read this.\n\n[^a]: Note.\n', true],
    ['reference before a colon', 'Text[^a]: more.\n\n[^a]: Note.\n', true],
    ['no note', 'Text.\n', false],
    ['inline note of Carve', 'Text ^[inline].\n', false],
    ['unused definition', 'Text.\n\n[^a]:\n  Note.\n\n[^b]: Note.\n', false],
    ['consecutive unused definitions', '[^a]: First.\n[^b]: Second.\n', false],
    ['literal marks', 'Use `[^0-9]` or \\[^a].\n\n```\n[^a-z]\n```\n', false],
  ] as const)('leaves links to numbered Djot notes to the Djot renderer: %s', async (_name, source, unknown) => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'guide.djot'), source);
    await writeFile(join(root, 'index.crv'), ['fn1', 'fnref7', 'fn1-2', 'fn0', 'note'].map((id) => `[x](guide.djot#${id})`).join('\n'));
    const workspace = await prepareWorkspace({ roots: [root] });
    for (const strict of [false, true]) {
      const review = await reviewWorkspace(workspace, 0, { strict });
      expect(review.projectWarnings.filter(({ rule }) => rule === 'broken-local-anchor').map(({ target }) => target))
        .toEqual([...(unknown ? [] : ['guide.djot#fn1', 'guide.djot#fnref7']), 'guide.djot#fn1-2', 'guide.djot#fn0', 'guide.djot#note']);
    }
  });

  it('keeps the anchor fold for Markdown targets only', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'guide.md'), '# Getting Started\n');
    await writeFile(join(root, 'guide.crv'), '# Getting Started\n');
    await writeFile(join(root, 'index.crv'), '[md](guide.md#getting-started)\n[carve](guide.crv#getting-started)\n');
    const review = await reviewWorkspace(await prepareWorkspace({ roots: [root] }), 0);
    const broken = review.projectWarnings.filter(({ rule }) => rule === 'broken-local-anchor');
    expect(broken.map(({ target }) => target)).toEqual(['guide.crv#getting-started']);
  });

  it('checks percent-encoded local paths and refuses malformed or escaping paths', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'target file.crv'), '# Present\n');
    await writeFile(join(root, 'index.crv'),
      '[present](target%20file.crv) [missing](gone%20file.crv) [bad](bad%ZZ.crv) [escape](%2e%2e/out.crv)\n');
    const review = await reviewWorkspace(await prepareWorkspace({ roots: [root] }), 0, { strict: true });
    expect(review.projectWarnings.map(({ rule, target }) => ({ rule, target }))).toEqual([
      { rule: 'missing-local-file', target: 'gone%20file.crv' },
      { rule: 'invalid-local-target', target: 'bad%ZZ.crv' },
      { rule: 'invalid-local-target', target: '%2e%2e/out.crv' },
    ]);
    expect(review.valid).toBe(false);
  });

  it('checks Markdown reference links and leaves code and unused definitions alone', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'index.md'),
      '[missing][ref]\n\n[ref]: missing.md\n[ref]: later.md\n[unused]: absent.md\n\n`[code][ref]`\n');
    const review = await reviewWorkspace(await prepareWorkspace({ roots: [root] }), 0, { strict: true });
    expect(review.projectWarnings.map(({ rule, target }) => ({ rule, target }))).toEqual([
      { rule: 'missing-local-file', target: 'missing.md' },
    ]);
    expect(review.checks.complete).toBe(true);
    expect(review.valid).toBe(false);
  });

  it('uses Markdown heading markup and duplicate-slug rules for Markdown targets', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'guide.md'), '# Hello <em>World</em>\n\n# Hello <em>World</em>\n');
    await writeFile(join(root, 'index.crv'),
      '[first](guide.md#hello-world) [second](guide.md#hello-world-1) [bad](guide.md#hello-world-2)\n');
    const review = await reviewWorkspace(await prepareWorkspace({ roots: [root] }), 0, { strict: true });
    expect(review.projectWarnings.map(({ rule, target }) => ({ rule, target }))).toEqual([
      { rule: 'broken-local-anchor', target: 'guide.md#hello-world-2' },
    ]);
  });

  it('locates Markdown links inside blockquotes and decodes heading entities', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'guide.md'), '# A &amp; B\n');
    await writeFile(join(root, 'index.md'), '> one\n> [missing](gone.md)\n\n[good](guide.md#a--b)\n');
    const review = await reviewWorkspace(await prepareWorkspace({ roots: [root] }), 0);
    expect(review.projectWarnings).toEqual([
      expect.objectContaining({ rule: 'missing-local-file', target: 'gone.md', line: 2, column: 3 }),
    ]);
  });

  it('accepts explicit ids on Carve blocks and reports stale includes in strict review', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'index.crv'), '[valid](guide.crv#summary) [missing](guide.crv#Gone)\n');
    await writeFile(join(root, 'guide.crv'), '{#summary}\nSales are 10.\n\n{{ code.txt @lines:50-60 }}\n');
    await writeFile(join(root, 'code.txt'), 'one\ntwo\n');
    const workspace = await prepareWorkspace({ roots: [root] });
    const ordinary = await reviewWorkspace(workspace, 0);
    expect(ordinary.projectWarnings.map(({ rule }) => rule)).toEqual(['broken-local-anchor']);
    const strict = await reviewWorkspace(workspace, 0, { strict: true });
    expect(strict.valid).toBe(false);
    expect(strict.projectWarnings.map(({ rule }) => rule)).toEqual(['include-warning', 'broken-local-anchor']);
    expect(strict.projectWarnings[0].message).toContain('include-lines-out-of-range');
    expect(strict.checks).toMatchObject({ includes: true, complete: true });
    expect(strict.filesRead).toEqual(['code.txt', 'guide.crv', 'index.crv']);
    expect(strict.includeDependencies).toEqual(expect.arrayContaining([expect.objectContaining({ path: 'guide.crv' })]));
    const partial = await reviewWorkspace(workspace, 0, { strict: true, limit: 1 });
    expect(partial).toMatchObject({ valid: false, truncated: true, checks: { complete: false } });
  });

  it('keeps strict include checks inside the scanned files and deduplicates nested warnings', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await mkdir(join(root, 'excluded'));
    await writeFile(join(root, 'index.crv'), '{{ child.crv }}\n\n{{ excluded/private.crv }}\n');
    await writeFile(join(root, 'child.crv'), '{{ code.txt @lines:50-60 }}\n');
    await writeFile(join(root, 'code.txt'), 'one\n');
    await writeFile(join(root, 'excluded', 'private.crv'), 'Private text.\n');
    const workspace = await prepareWorkspace({ roots: [root], review: { exclude: ['excluded'] } });
    const review = await reviewWorkspace(workspace, 0, { strict: true });
    expect(review.filesRead).toEqual(['child.crv', 'code.txt', 'index.crv']);
    expect(review.scope.excluded).toEqual(['excluded']);
    expect(review.projectWarnings.filter(({ message }) => message.includes('include-lines-out-of-range'))).toHaveLength(1);
    // C2-N-013, C2-N-070: the 0.2 parse names the resolver cause; an excluded file is refused as outside the root.
    expect(review.projectWarnings.some(({ message }) => message.includes('include-outside-root'))).toBe(true);
    expect(review.checks.complete).toBe(false);
  });

  it('resolves anchors brought into a Carve file by an include in strict review', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'index.crv'), '{{ child.crv }}\n');
    await writeFile(join(root, 'child.crv'), '{#inside}\nIncluded paragraph.\n');
    await writeFile(join(root, 'links.crv'), '[inside](index.crv#inside)\n');
    const review = await reviewWorkspace(await prepareWorkspace({ roots: [root] }), 0, { strict: true });
    expect(review.projectWarnings).toEqual([]);
  });

  it('checks resolved reference links and renames no included id', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'child.crv'), '{#same}\nChild.\n');
    await writeFile(join(root, 'index.crv'), '{#same}\nParent.\n\n{{ child.crv }}\n\n[missing][target]\n\n[target]: child.crv#Gone\n');
    const review = await reviewWorkspace(await prepareWorkspace({ roots: [root] }), 0, { strict: true });
    expect(review.projectWarnings.map(({ rule, target }) => ({ rule, target }))).toEqual([
      { rule: 'broken-local-anchor', target: 'child.crv#Gone' },
    ]);
    // C2-N-057: 0.2 renames no authored id across included files, so there is no include-id-rename.
    expect(review.includeAdjustments).toEqual([]);
  });

  it('compares reference graph keys exactly', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carve-mcp-'));
    await writeFile(join(root, 'index.crv'), '# Home\n\n[home](index.crv#home)\n\n[^Note]: Upper\n\nUsed[^note].');
    const graph = await buildReferenceGraph(await prepareWorkspace({ roots: [root] }), 0);
    expect(graph.brokenReferences.map(({ id }) => id)).toEqual(['index.crv#home', 'note']);
    expect(graph.orphans).toEqual([expect.objectContaining({ kind: 'footnote', id: 'Note' })]);
  });
});
