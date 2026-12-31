import { describe, expect, it } from 'vitest';
import { ENGINE_VERSION as LIB_VERSION } from './engine.js';
import { createRequire } from 'node:module';
import { sha256Text } from './blocks.js';
const { version: mcpVersion } = createRequire(import.meta.url)('../package.json') as { version: string };
import { applyReversibleStructuredAstPatch, applyStructuredAstPatch, createReversibleStructuredAstPatch, createStructuredAstPatch, format, lint, MAX_AST_PATCH_OPERATIONS, MAX_SEMANTIC_EDIT_STEPS, MAX_SOURCE_BYTES, migrate, parse, parseForTool, planSemanticAstEdit, render, selectAstNodes, upgrade, validateSource } from './tools.js';
import { diagnoseAndFix } from './diagnostics.js';
import { compatibilityMatrix } from './compatibility.js';

describe('Carve operations', () => {
  it('lints valid input', () => expect(lint('# Hello').valid).toBe(true));
  it('returns positioned lint warnings', () => {
    expect(lint(':::')).toMatchObject({
      valid: false,
      warningCount: 1,
      warnings: [{ line: 1, column: 1, rule: 'unclosed-container-fence' }],
    });
  });
  it('previews, applies, and reverses safe diagnostic fixes', () => {
    const source = '::: note\nBody';
    const preview = diagnoseAndFix(source);
    expect(preview).toMatchObject({ warningCount: 1, fixes: [{ applicability: 'automatic' }], appliedFixIds: [], value: source });
    const applied = diagnoseAndFix(source, [], [preview.fixes[0]!.id]);
    expect(applied).toMatchObject({ value: '::: note\nBody\n:::\n', remainingWarningCount: 0, remainingValid: true });
    expect(applied.undoPatch.edits).toHaveLength(1);
    expect(diagnoseAndFix(source, [], [preview.fixes[0]!.id, preview.fixes[0]!.id]).value).toBe('::: note\nBody\n:::\n');
    expect(() => diagnoseAndFix(source, [], ['missing-fix'])).toThrow(/Unknown fix id/);
  });
  it('converts lint UTF-16 positions to UTF-8 patch offsets', () => {
    const source = '😀\u202e text';
    const preview = diagnoseAndFix(source);
    const applied = diagnoseAndFix(source, [], [preview.fixes[0]!.id]);
    expect(applied.value).toBe('😀 text');
    expect(applied.patch.edits[0]).toMatchObject({ start: 4, end: 7, replacement: '' });
  });
  it('refuses to auto-apply writer-review diagnostics', () => {
    const preview = diagnoseAndFix('See </#missing>.');
    expect(preview.fixes[0]).toMatchObject({ applicability: 'writer-review', edit: null });
    expect(() => diagnoseAndFix('See </#missing>.', [], [preview.fixes[0]!.id])).toThrow(/writer review/);
  });
  it('formats source canonically', () => expect(format('# Hello').value).toContain('Hello'));
  it('renders HTML', () => {
    expect(render('= Hello', 'html').value).toContain('<h1');
  });
  // The 0.1 Markdown, plain-text and ANSI writers return through the 0.2 writer registry (`@markup-carve/carve/export`).
  it('renders Markdown through the markdown writer', () => {
    expect(render('= Hello', 'markdown').value).toBe('# Hello\n');
  });
  it('renders plain text through the plain-text writer', () => {
    expect(render('= Hello', 'plain').value).toBe('Hello\n');
  });
  it('renders ANSI through the ansi writer', () => {
    expect(render('= Hello', 'ansi').value).toContain('Hello');
  });
  it('passes smartTypography to the export writers', () => {
    expect(render('"Wait..."', 'markdown', { smartTypography: true }).value).toBe('“Wait…”\n');
    expect(render('"Wait..."', 'markdown', { smartTypography: false }).value).toBe('"Wait..."\n');
  });
  it('reports target-specific warnings and rendering losses', () => {
    // A raw fence names its format after a space (C2-B-225).
    const github = compatibilityMatrix('Contact @person', ['github']);
    expect(github).toMatchObject({ compatible: false, summary: { warning: 1 }, targets: [{ target: 'github', status: 'warning', warningCount: 1 }] });
    const lossy = compatibilityMatrix('``` =latex\nx\n```', ['plain', 'pdf']);
    expect(lossy.summary.lossy).toBeGreaterThan(0);
    expect(lossy.targets.find(({ target }) => target === 'pdf')?.status).toBe('lossy');
    expect(lossy.targets.some(({ suggestions }) => suggestions.length > 0)).toBe(true);
    expect(() => compatibilityMatrix('# Hello', [])).toThrow(/between 1 and 7/);
  });
  it('applies named presets and extensions', () => {
    expect(render('= Héllo', 'html', { preset: 'portable' }).value).toContain('id="hello"');
    expect(render('= Héllo', 'html', { headingIds: 'keep-case' }).value).toContain('id="Héllo"');
    expect(() => render('= Hello', 'markdown', { preset: 'static-html' })).toThrow(/HTML target/);
    const tabs = ':::: tabs\n::: tab "Install"\nRun.\n:::\n::::\n';
    expect(render(tabs, 'html', { extensions: ['tabs'] }).value).toContain('Install');
  });
  it('links bare URLs with the autolink extension', () => {
    expect(render('Visit https://example.com', 'html', { extensions: ['autolink'] }).value).toContain('<a href=');
  });
  it('renders semantic spans with the semantic-spans extension', () => {
    expect(render('[x]{samp}', 'html', { extensions: ['semantic-spans'] }).value).toBe('<p><samp>x</samp></p>');
  });
  // C2-X-057: the 0.2 wikilink is the inline extension `:wiki[Page]`, not the 0.1 `[[Page]]`.
  it('links wiki targets with the wikilinks extension', () => {
    expect(render(':wiki[Page]', 'html', { extensions: ['wikilinks'] }).value).toContain('<a href="page" class="wikilink"');
  });
  // UPGRADING (smartTypography): 0.2 takes a boolean only, so the 0.1 `{ quotes: false }` shape is gone.
  it('substitutes typographic glyphs on request', () => {
    expect(render('"Wait..." -- it\'s fine', 'html', { smartTypography: true }).value).toContain('<p>“Wait…” – it’s fine</p>');
  });
  it('blanks a denied destination at either sanitizeUrls setting', () => {
    const source = '[x](javascript:alert(1))\n';
    const reported = render(source, 'html', { sanitizeUrls: true });
    expect(reported.value).toBe('<p><a href="">x</a></p>');
    expect(reported.losses.map(({ code }) => code)).toStrictEqual(['destination-denied']);
    const silent = render(source, 'html', { sanitizeUrls: false });
    expect(silent.value).toBe(reported.value);
    expect(silent).toMatchObject({ losses: [], totalLosses: 0, truncated: false });
  });
  it('keeps untrusted HTML inert unless explicitly enabled', () => {
    const source = '`<script>alert(1)</script>`{=html}';
    expect(render(source, 'html').value).not.toContain('<script>');
    expect(render(source, 'html', { allowRawHtml: true }).value).toContain('<script>');
  });
  it('returns a position-aware AST', () => expect(parse('# Hello')).toMatchObject({ type: 'document' }));
  it('creates and applies position-independent AST patches', () => {
    const before = parse('= Before');
    const after = parse('= After');
    const patch = createStructuredAstPatch(before, after);
    expect(patch.operationCount).toBeGreaterThan(0);
    expect(patch.changes).toEqual(expect.arrayContaining([expect.objectContaining({ summary: expect.stringContaining('heading') })]));
    expect(patch.operations).toEqual(expect.arrayContaining([expect.objectContaining({ op: 'replace' })]));
    // C2-A-010: a 0.2 tree carries srcByteLength only for measured source, so positions and lengths stay out of patches.
    expect(JSON.stringify(patch.operations)).not.toContain('"pos"');
    const applied = applyStructuredAstPatch(before, patch.operations);
    expect(applied.ast).toEqual(expect.objectContaining({ type: 'document', astVersion: '3.0' }));
    expect(JSON.stringify(applied.ast)).not.toContain('"pos"');
    expect(applied.source).toContain('After');
  });
  it('selects stable semantic nodes and reports ambiguous type matches', () => {
    const ast = parse('= First\n\nText\n\n= Second\n\n[^n]: Note');
    expect(selectAstNodes(ast, { kind: 'heading-id', value: 'First' })).toMatchObject({ matchCount: 1, matches: [{ type: 'heading', identity: 'First', preview: 'First' }] });
    expect(selectAstNodes(ast, { kind: 'footnote-label', value: 'n' })).toMatchObject({ matchCount: 1, matches: [{ type: 'footnote', identity: 'n' }] });
    expect(selectAstNodes(ast, { kind: 'node-type', value: 'heading' }).matchCount).toBe(2);
  });
  it('selects any block by its author-written element ID', () => {
    const source = '{#intro}\nOpening paragraph.\n\n{#box}\n::: note\nInside.\n:::\n\n{#snippet}\n```js\nx = 1\n```\n\n{#steps}\n- a\n- b\n\n{#grid}\n|= a |= b |\n| 1 | 2 |\n';
    const ast = parse(source);
    for (const [id, type, path] of [['intro', 'paragraph', '/children/0'], ['box', 'admonition', '/children/1'], ['snippet', 'code_block', '/children/2'], ['steps', 'list', '/children/3'], ['grid', 'table', '/children/4']]) {
      expect(selectAstNodes(ast, { kind: 'id', value: id })).toMatchObject({ matchCount: 1, matches: [{ path, type, identity: id }] });
      expect(selectAstNodes(ast, { kind: 'heading-id', value: id }).matchCount).toBe(0);
    }
    expect(selectAstNodes(parse('= Title'), { kind: 'id', value: 'Title' })).toMatchObject({ matchCount: 1, matches: [{ type: 'heading' }] });
    expect(selectAstNodes(ast, { kind: 'id', value: 'missing' }).matchCount).toBe(0);
    const plan = planSemanticAstEdit(source, { kind: 'id', value: 'intro' }, { kind: 'replace-text', text: 'Rewritten.' });
    expect(plan.match).toMatchObject({ path: '/children/0', identity: 'intro' });
    expect(applyReversibleStructuredAstPatch(source, plan.reversiblePatch).source).toBe(source.replace('Opening paragraph.', 'Rewritten.'));
  });
  it('bounds selectors and reports empty, missing, and truncated results', () => {
    const source = Array.from({ length: 101 }, (_, index) => `# Heading ${index}`).join('\n\n');
    const selected = selectAstNodes(parse(source), { kind: 'node-type', value: 'heading' });
    expect(selected).toMatchObject({ matchCount: 101, truncated: true });
    expect(selected.matches).toHaveLength(100);
    expect(selectAstNodes(parse('# Hello'), { kind: 'heading-id', value: 'missing' })).toMatchObject({ matchCount: 0, matches: [], truncated: false });
    expect(() => selectAstNodes(parse('# Hello'), { kind: 'heading-id', value: '' })).toThrow(/must not be empty/);
    expect(() => selectAstNodes(parse('# Hello'), { kind: 'heading-id', value: 'x'.repeat(257) })).toThrow(/256/);
  });
  it('describes collection changes and keeps explanations human-readable', () => {
    const before = parse('# Heading\n\nFirst\n\nSecond');
    const after = parse('# Heading\n\nFirst');
    const patch = createStructuredAstPatch(before, after);
    expect(patch.changes).toEqual(expect.arrayContaining([
      expect.objectContaining({ kind: 'remove', summary: expect.stringMatching(/^Removed 1 item in/) }),
    ]));
    expect(patch.changes.every(({ target, summary }) => !target.includes('\n') && !summary.includes('\n'))).toBe(true);
    const mixed = createStructuredAstPatch(parse('- a\n- b'), parse('- x\n- b\n- c'));
    expect(mixed.changes).toEqual(expect.arrayContaining([
      // C2-A-053: list items are `children` in 0.2.
      expect.objectContaining({ kind: 'replace', summary: expect.stringMatching(/^Changed children on list/) }),
    ]));
  });
  it('plans exact, reversible semantic edits without writing', () => {
    const source = '= Before\n\nBody';
    const plan = planSemanticAstEdit(source, { kind: 'heading-id', value: 'Before' }, { kind: 'replace-text', text: 'After' });
    expect(plan).toMatchObject({
      edit: { kind: 'replace-text' }, match: { type: 'heading', identity: 'Before', preview: 'Before' },
      reversiblePatch: { version: 1, changes: expect.any(Array) },
      sourcePatch: { sourceFingerprint: expect.stringMatching(/^fnv1a64:/), edits: expect.any(Array) },
    });
    const applied = applyReversibleStructuredAstPatch(source, plan.reversiblePatch);
    expect(applied.source).toContain('= After');
    expect(applied.source).toContain('{#Before}');
    expect(applyReversibleStructuredAstPatch(applied.source, plan.reversiblePatch, true).source).toContain('= Before');
    expect(plan.notices).toEqual(expect.arrayContaining([expect.stringContaining('Preserved heading ID'), expect.stringContaining('inline formatting')]));

    const renamed = planSemanticAstEdit(source, { kind: 'heading-id', value: 'Before' }, { kind: 'rename-heading-id', id: 'intro' });
    const renamedSource = applyReversibleStructuredAstPatch(source, renamed.reversiblePatch).source;
    expect(renamedSource).toContain('{#intro}');
    expect(applyReversibleStructuredAstPatch(renamedSource, renamed.reversiblePatch, true).source).toContain('= Before');
  });
  it('plans structural semantic edits and rejects unsafe selection', () => {
    const paragraph = { type: 'paragraph', children: [{ type: 'text', value: 'New' }] };
    const deleted = planSemanticAstEdit('= Title\n\nBody', { kind: 'node-type', value: 'paragraph' }, { kind: 'delete-node' });
    expect(applyReversibleStructuredAstPatch('= Title\n\nBody', deleted.reversiblePatch).source).not.toContain('Body');
    const replaced = planSemanticAstEdit('= Title\n\nBody', { kind: 'node-type', value: 'paragraph' }, { kind: 'replace-node', node: paragraph });
    expect(applyReversibleStructuredAstPatch('= Title\n\nBody', replaced.reversiblePatch).source).toContain('New');
    const inserted = planSemanticAstEdit('= Title', { kind: 'heading-id', value: 'Title' }, { kind: 'insert-after', node: paragraph });
    expect(applyReversibleStructuredAstPatch('= Title', inserted.reversiblePatch).source).toContain('New');
    const insertedBefore = planSemanticAstEdit('= Title', { kind: 'heading-id', value: 'Title' }, { kind: 'insert-before', node: paragraph });
    expect(applyReversibleStructuredAstPatch('= Title', insertedBefore.reversiblePatch).source.startsWith('New')).toBe(true);
    expect(() => planSemanticAstEdit('= A\n\n= B', { kind: 'node-type', value: 'heading' }, { kind: 'delete-node' })).toThrow(/matched 2/);
    const byPath = planSemanticAstEdit('= A\n\n= B', { kind: 'ast-path', value: '/children/1' }, { kind: 'delete-node' });
    expect(applyReversibleStructuredAstPatch('= A\n\n= B', byPath.reversiblePatch).source).not.toContain('= B');
    expect(() => planSemanticAstEdit('= A', { kind: 'heading-id', value: 'missing' }, { kind: 'delete-node' })).toThrow(/did not match/);
    expect(() => planSemanticAstEdit('= A\n\n= B', { kind: 'heading-id', value: 'A' }, { kind: 'rename-heading-id', id: 'B' })).toThrow(/already in use/);
    expect(() => planSemanticAstEdit('Text[^a]\n\n[^a]: Note\n', { kind: 'footnote-label', value: 'a' }, { kind: 'delete-node' })).toThrow(/references remain/);
    expect(() => planSemanticAstEdit('Body', { kind: 'node-type', value: 'paragraph' }, { kind: 'replace-text', text: 'a\n\nb' })).toThrow(/line breaks/);
    expect(() => planSemanticAstEdit('= A', { kind: 'heading-id', value: 'A' }, { kind: 'delete-node', text: 'ignored' } as never)).toThrow(/does not accept text/);
    expect(() => planSemanticAstEdit('= A', { kind: 'heading-id', value: 'A' }, { kind: 'replace-text', text: 'A' })).toThrow(/would not change/);
    expect(() => planSemanticAstEdit('= A', { kind: 'heading-id', value: 'A' }, { kind: 'rename-heading-id', id: 'bad\nid' })).toThrow(/control characters/);
  });
  it('plans edits for source documents larger than their positioned AST limit', () => {
    const source = 'a'.repeat(200_000);
    const plan = planSemanticAstEdit(source, { kind: 'node-type', value: 'paragraph' }, { kind: 'replace-text', text: 'Short' });
    expect(plan.sourcePatch.sourceBytes).toBe(200_000);
  });
  it('plans multiple semantic edits atomically against the original source', () => {
    const source = '= A\n\n= B';
    const plan = planSemanticAstEdit(source, { kind: 'heading-id', value: 'B' }, { kind: 'rename-heading-id', id: 'A' }, [
      { selector: { kind: 'heading-id', value: 'A' }, edit: { kind: 'rename-heading-id', id: 'C' } },
    ]);
    expect(plan).toMatchObject({ editCount: 2, steps: [
      { selector: { value: 'B' }, match: { identity: 'B' } },
      { selector: { value: 'A' }, match: { identity: 'A' } },
    ] });
    const applied = applyReversibleStructuredAstPatch(source, plan.reversiblePatch);
    expect(applied.source).toContain('{#A}');
    expect(applied.source).toContain('{#C}');
    expect(applyReversibleStructuredAstPatch(applied.source, plan.reversiblePatch, true).source).toContain('= A');
  });
  it('keeps single-edit output compatible and tolerates existing heading ID collisions', () => {
    const source = '{#same}\n= A\n\n{#same}\n= B\n\nBody';
    const plan = planSemanticAstEdit(source, { kind: 'node-type', value: 'paragraph' }, { kind: 'replace-text', text: 'Updated' });
    expect(plan).toMatchObject({ editCount: 1, steps: [{ edit: { kind: 'replace-text' } }] });
    expect(applyReversibleStructuredAstPatch(source, plan.reversiblePatch).source).toContain('Updated');
    expect(() => planSemanticAstEdit('= A\n\n= B', { kind: 'heading-id', value: 'B' }, { kind: 'rename-heading-id', id: 'A' })).toThrow(/already in use/);
  });
  it('orders structural steps safely and rejects overlapping targets', () => {
    const source = 'One\n\nTwo\n\nThree';
    const plan = planSemanticAstEdit(source, { kind: 'ast-path', value: '/children/0' }, { kind: 'delete-node' }, [
      { selector: { kind: 'ast-path', value: '/children/2' }, edit: { kind: 'delete-node' } },
    ]);
    expect(applyReversibleStructuredAstPatch(source, plan.reversiblePatch).source.trim()).toBe('Two');
    expect(() => planSemanticAstEdit('= A', { kind: 'heading-id', value: 'A' }, { kind: 'replace-text', text: 'B' }, [
      { selector: { kind: 'ast-path', value: '/children/0/children/0' }, edit: { kind: 'delete-node' } },
    ])).toThrow(/overlapping/);
    const tooMany = Array.from({ length: MAX_SEMANTIC_EDIT_STEPS }, () => ({ selector: { kind: 'heading-id', value: 'A' } as const, edit: { kind: 'delete-node' } as const }));
    expect(() => planSemanticAstEdit('= A', { kind: 'heading-id', value: 'A' }, { kind: 'delete-node' }, tooMany)).toThrow(/at most 100/);
  });
  it('applies text edits before structural edits resolved against the original AST', () => {
    const source = 'One\n\nTwo\n\nThree';
    const plan = planSemanticAstEdit(source, { kind: 'ast-path', value: '/children/0' }, { kind: 'delete-node' }, [
      { selector: { kind: 'ast-path', value: '/children/2' }, edit: { kind: 'replace-text', text: 'Updated' } },
    ]);
    expect(applyReversibleStructuredAstPatch(source, plan.reversiblePatch).source).toBe('Two\n\nUpdated\n');
  });
  it('allows linked edits to remove a footnote and its references together', () => {
    const source = 'Text[^a]\n\n[^a]: Note\n';
    const paragraph = { type: 'paragraph', children: [{ type: 'text', value: 'Text' }] };
    const plan = planSemanticAstEdit(source, { kind: 'ast-path', value: '/children/0' }, { kind: 'replace-node', node: paragraph }, [
      { selector: { kind: 'footnote-label', value: 'a' }, edit: { kind: 'delete-node' } },
    ]);
    expect(applyReversibleStructuredAstPatch(source, plan.reversiblePatch).source).toBe('Text\n');
  });
  it('rejects malformed or excessive AST patches', () => {
    const ast = parse('= Hello');
    expect(() => applyStructuredAstPatch(ast, [{ op: 'replace', path: '/nope', value: true }])).toThrow(/does not exist/);
    expect(() => createStructuredAstPatch({ type: 'doc' }, ast)).toThrow(/document/);
    expect(() => applyStructuredAstPatch(ast, [{ op: 'move', path: '/children/0', value: true }])).toThrow(/unknown patch operation/);
    expect(() => applyStructuredAstPatch(ast, [{ op: 'remove', path: '/children/0', value: true }])).toThrow(/must not carry a value/);
    expect(() => applyStructuredAstPatch(ast, Array.from({ length: MAX_AST_PATCH_OPERATIONS + 1 }, () => ({ op: 'remove', path: '/children/0' })))).toThrow(/limit/);
    expect(() => applyStructuredAstPatch(ast, [{ op: 'replace', path: '/children/0', value: 'x'.repeat(MAX_SOURCE_BYTES) }])).toThrow(/limit/);
  });
  it('orders patch paths deterministically by code point', () => {
    const before = parse('[x]{Foo="1" bar="2"}');
    const after = parse('[x]{Foo="9" bar="8"}');
    // C2-A-032: keyValues is a list of [key, value] pairs, so a value is addressed by index.
    expect(createStructuredAstPatch(before, after).operations.map(({ path }) => path)).toEqual([
      '/children/0/children/0/attrs/keyValues/0/1',
      '/children/0/children/0/attrs/keyValues/1/1',
    ]);
  });
  it('normalizes the returned AST to match its rendered source', () => {
    const ast = parse('Body');
    // C2-A-179: 0.2 renames the footnote `label` to `key`.
    const footnote = { type: 'footnote', key: 'note', namespace: 'footnote', children: [{ type: 'paragraph', children: [{ type: 'text', value: 'Note' }] }] };
    const applied = applyStructuredAstPatch(ast, [{ op: 'replace', path: '/children', value: [footnote, ...ast.children] }]);
    expect(createStructuredAstPatch(applied.ast, parse(applied.source)).operationCount).toBe(0);
  });
  it('creates, applies, and reverses stale-guarded AST patches as source edits', () => {
    const beforeSource = '= Before\n\nBody   \n';
    const before = parse(beforeSource);
    const after = parse('= After\n\nBody   \n');
    const patch = createReversibleStructuredAstPatch(before, after);
    expect(patch).toMatchObject({ version: 1, beforeFingerprint: expect.stringMatching(/^fnv1a64:/), forward: expect.any(Array), inverse: expect.any(Array) });
    const applied = applyReversibleStructuredAstPatch(beforeSource, patch);
    expect(applied).toMatchObject({ direction: 'forward', source: expect.stringContaining('= After'), sourcePatch: { sourceFingerprint: expect.stringMatching(/^fnv1a64:/), edits: expect.any(Array) } });
    const reverted = applyReversibleStructuredAstPatch(applied.source, patch, true);
    expect(reverted.source).toContain('= Before');
    expect(() => applyReversibleStructuredAstPatch('= Stale', patch)).toThrow(/precondition/);
    expect(() => applyReversibleStructuredAstPatch(beforeSource, { ...patch, forward: [] })).toThrow(/postcondition/);
    expect(() => applyReversibleStructuredAstPatch(beforeSource, { ...patch, inverse: [] })).toThrow(/reverse direction/);
    const { changes: _changes, ...legacyPatch } = patch;
    expect(applyReversibleStructuredAstPatch(beforeSource, legacyPatch).source).toContain('= After');
  });
  it('fingerprints author keyValues without treating their type as an AST node', () => {
    const first = parse('[x]{type=widget pos=1}');
    const second = parse('[x]{type=widget pos=2}');
    const fingerprints = createReversibleStructuredAstPatch(first, second);
    expect(fingerprints.beforeFingerprint).not.toBe(fingerprints.afterFingerprint);
    const patch = createReversibleStructuredAstPatch(first, parse('[y]{type=widget pos=1}'));
    expect(() => applyReversibleStructuredAstPatch('[x]{type=widget pos=2}', patch)).toThrow(/precondition/);
  });
  it('keeps the id of an imported table with a width gap', () => {
    const table = '<table id="t"><colgroup><col><col style="width:30%"></colgroup><tr><td>a</td><td>b</td></tr></table>';
    const imported = migrate(table, 'html');
    expect(imported.value).toBe('{#t}\n| a | b |\n');
    expect(imported.report.diagnostics.map(({ code }) => code)).toEqual(['field-unspellable']);
  });
  // UPGRADING (migrate helpers): 0.2 imports HTML in the core entry and Markdown, GFM, Djot and BBCode
  // through `@markup-carve/carve/import`; the report is schema 3 and the writer spells strong with one `*` pair.
  it('imports each 0.2 input format', () => {
    expect(migrate('<strong>Hello</strong>', 'html')).toMatchObject({
      value: expect.stringContaining('*Hello*'),
      report: { schemaVersion: 3, sourceFormat: 'html', diagnostics: expect.any(Array) },
    });
    for (const [format, source] of [['markdown', '**Hello**'], ['gfm', '**Hello** ~~gone~~'], ['djot', '*Hello*'], ['bbcode', '[b]Hello[/b]']] as const) {
      expect(migrate(source, format), format).toMatchObject({
        value: expect.stringContaining('*Hello*'),
        report: { schemaVersion: 3, sourceFormat: format, diagnostics: expect.any(Array) },
      });
    }
  });
  it('converts a GFM table with gfm and keeps it as text with strict markdown', () => {
    const table = '| a | b |\n|---|--:|\n| 1 | 2 |\n';
    expect(migrate(table, 'gfm').value).toBe('|= a |={>} b |\n| 1 | 2 |\n');
    expect(migrate(table, 'markdown').value).toMatch(/^\\\| a \| b \|/);
  });
  it.skip('reports per-construct Markdown import fidelity (no preserved-construct records in the 0.2 import diagnostics, markup-carve/carve-js#5133)', () => {
    expect(migrate('**Hello**', 'markdown').report.diagnostics).toEqual(expect.arrayContaining([
      expect.objectContaining({ code: 'markdown-strong', fidelity: 'preserved' }),
    ]));
  });
  // C2-M-051: a denied destination is reported as import-destination-denied; a Markdown import reads
  // library HTML, so its findings name no range of the input.
  it('keeps the warnings of a successful Markdown import', () => {
    expect(migrate('[x](javascript:foo)\n', 'markdown').report.diagnostics).toEqual([
      expect.objectContaining({ code: 'import-destination-denied', severity: 'warning' }),
    ]);
  });
  it('returns the patched tree as its written source reads back', () => {
    const before = parse('= Old\n');
    const applied = applyStructuredAstPatch(before, [{ op: 'replace', path: '/children/0/children/0/value', value: 'New' }]);
    expect(applied.source).toBe('= New\n');
    expect(applied.ast.children[0]).toMatchObject({ type: 'heading', generatedId: 'New' });
  });
  it('keeps core AST ids on several node kinds through a patch', () => {
    type IdNode = { id?: string; children?: IdNode[] };
    const child = (node: IdNode, index: number) => node.children![index]!;
    const ast = parse('= Title\n\nBody text.\n\n- item\n\n|= Head |= Qty |\n| Cell | 2 |\n');
    const nodes = ast.children as IdNode[];
    const [heading, paragraph, list, table] = nodes;
    const item = child(list!, 0);
    const cell = child(child(child(table!, 0), 0), 0);
    const text = child(paragraph!, 0);
    for (const [node, id] of [[heading!, 'heading-1'], [paragraph!, 'paragraph-1'], [item, 'item-1'], [cell, 'cell-1'], [text, 'text-1']] as const) node.id = id;
    const result = applyStructuredAstPatch(ast, [
      { op: 'replace', path: '/children/1/children/0/value', value: 'Changed text.' },
      { op: 'replace', path: '/children/1/children/0/id', value: 'text-2' },
    ]);
    const ids = (tree: typeof ast) => {
      const current = tree.children as IdNode[];
      return [current[0]!.id, current[1]!.id, child(current[1]!, 0).id,
        child(current[2]!, 0).id, child(child(child(current[3]!, 0), 0), 0).id];
    };
    expect(ids(result.ast)).toEqual(['heading-1', 'paragraph-1', 'text-2', 'item-1', 'cell-1']);
    expect(ids(ast)).toEqual(['heading-1', 'paragraph-1', 'text-1', 'item-1', 'cell-1']);
    expect(result.source).toContain('Changed text.');
  });
  it('keeps both text ids when source writing joins adjacent nodes', () => {
    type IdNode = { id?: string; generatedId?: string; children?: IdNode[] };
    const ast = parse('= Before\n');
    const heading = ast.children[0] as IdNode;
    heading.id = 'heading-1';
    heading.children![0]!.id = 'original';
    const result = applyStructuredAstPatch(ast, [{
      op: 'add', path: '/children/0/children/1', value: { type: 'text', value: 'After', id: 'added' },
    }]);
    const returned = result.ast.children[0] as IdNode;
    expect(result.source).toBe('= BeforeAfter\n');
    expect(returned).toMatchObject({ id: 'heading-1', generatedId: 'BeforeAfter' });
    expect(returned.children!.map((node) => node.id)).toEqual(['original', 'added']);
  });
  it('does not move an id to a sibling when writing drops its empty node', () => {
    type IdNode = { id?: string; generatedId?: string; children?: IdNode[] };
    const ast = parse('= Before\n');
    (ast.children[0] as IdNode).children![0]!.id = 'original';
    const result = applyStructuredAstPatch(ast, [
      { op: 'replace', path: '/children/0/children/0/value', value: '' },
      { op: 'add', path: '/children/0/children/1', value: { type: 'text', value: 'After' } },
    ]);
    const returned = result.ast.children[0] as IdNode;
    expect(result.source).toBe('= After\n');
    expect(returned.generatedId).toBe('After');
    expect(returned.children!.map((node) => node.id)).toEqual(['original', undefined]);
  });
  it('returns the canonical reparse when joined text nodes have no ids', () => {
    const ast = parse('Body\n');
    const result = applyStructuredAstPatch(ast, [{
      op: 'add', path: '/children/0/children/1', value: { type: 'text', value: 'After' },
    }]);
    expect(result.source).toBe('BodyAfter\n');
    expect(result.ast.children[0]).toMatchObject({ children: [{ type: 'text', value: 'BodyAfter' }] });
  });
  it('refreshes derived reference numbers when an id-bearing tree reorders references', () => {
    type ReferenceNode = { type: string; number?: number };
    type Paragraph = { children: ReferenceNode[] };
    const ast = parse('[^a]: A\n\n[^b]: B\n\nFirst [^a] and [^b].\n');
    ast.id = 'host-root';
    const children = structuredClone((ast.children[2] as Paragraph).children);
    [children[1], children[3]] = [children[3]!, children[1]!];
    const result = applyStructuredAstPatch(ast, [{ op: 'replace', path: '/children/2/children', value: children }]);
    expect(result.ast.id).toBe('host-root');
    expect((result.ast.children[2] as Paragraph).children.filter((node) => node.type === 'footnote_ref')
      .map((node) => node.number)).toEqual([1, 2]);
  });
  it('keeps canonical merged children when only the parent has an id', () => {
    const ast = parse('A *bold* word.\n');
    (ast.children[0] as { id?: string }).id = 'paragraph-id';
    const result = applyStructuredAstPatch(ast, [{ op: 'remove', path: '/children/0/children/1' }]);
    expect(result.source).toBe('A  word.\n');
    expect(result.ast.children[0]).toMatchObject({
      id: 'paragraph-id', children: [{ type: 'text', value: 'A  word.' }],
    });
  });
  it('renumbers references after a text merge shifts their paths', () => {
    type ReferenceNode = { type: string; number?: number; value?: string };
    type Paragraph = { children: ReferenceNode[] };
    const ast = parse('[^a]: A\n\n[^b]: B\n\nFirst [^a] and [^b].\n');
    ast.id = 'host-root';
    const children = structuredClone((ast.children[2] as Paragraph).children);
    [children[1], children[3]] = [children[3]!, children[1]!];
    children.splice(1, 0, { type: 'text', value: 'EXTRA ' });
    const result = applyStructuredAstPatch(ast, [{ op: 'replace', path: '/children/2/children', value: children }]);
    expect(result.ast.id).toBe('host-root');
    expect((result.ast.children[2] as Paragraph).children.filter((node) => node.type === 'footnote_ref')
      .map((node) => node.number)).toEqual([1, 2]);
  });
  it('keeps ids on canonically trimmed text', () => {
    type IdNode = { id?: string; children?: IdNode[]; value?: string };
    const ast = parse('Hello\n');
    ast.id = 'root-id';
    (ast.children[0] as IdNode).children![0]!.id = 'text-id';
    const result = applyStructuredAstPatch(ast, [{
      op: 'replace', path: '/children/0/children/0/value', value: 'Hello ',
    }]);
    expect(result.source).toBe('Hello\n');
    expect(result.ast.id).toBe('root-id');
    expect((result.ast.children[0] as IdNode).children![0]).toMatchObject({ id: 'text-id', value: 'Hello' });
  });
  it('renumbers inline footnotes after a text merge shifts their paths', () => {
    type InlineNode = { type: string; number?: number; value?: string };
    const ast = parse('A ^[one] and ^[two].\n');
    ast.id = 'host-root';
    const children = structuredClone((ast.children[0] as { children: InlineNode[] }).children);
    [children[1], children[3]] = [children[3]!, children[1]!];
    children.splice(1, 0, { type: 'text', value: 'EXTRA ' });
    const result = applyStructuredAstPatch(ast, [{ op: 'replace', path: '/children/0/children', value: children }]);
    expect(result.ast.id).toBe('host-root');
    expect((result.ast.children[0] as { children: InlineNode[] }).children
      .filter((node) => node.type === 'inline_footnote').map((node) => node.number)).toEqual([1, 2]);
  });
  it('refreshes resolved table alignment when an id-bearing patch changes a header', () => {
    const ast = parse('|={>} H |= Q |\n| a | b |\n');
    ast.id = 'host-root';
    const result = applyStructuredAstPatch(ast, [{ op: 'replace',
      path: '/children/0/children/0/children/0/children/0/align', value: 'left' }]);
    const table = result.ast.children[0] as { columns: Array<{ resolvedAlign?: string }> };
    expect(result.ast.id).toBe('host-root');
    expect(table.columns[0].resolvedAlign).toBe('left');
    expect(table.columns).toEqual((parse(result.source).children[0] as typeof table).columns);
  });
  it('keeps distinct direct link destinations when adjacent text shifts their paths', () => {
    const ast = parse('A[one](https://one.example)[two](https://two.example)\n');
    ast.id = 'host-root';
    const result = applyStructuredAstPatch(ast, [{ op: 'add', path: '/children/0/children/1',
      value: { type: 'text', value: 'B', id: 'added' } }]);
    const links = (result.ast.children[0] as { children: Array<{ type: string; href?: string }> })
      .children.filter((node) => node.type === 'link');
    expect(links.map((node) => node.href)).toEqual(['https://one.example', 'https://two.example']);
    expect(result.ast.id).toBe('host-root');
  });
  it('refreshes resolved abbreviation and reference-link fields after definition edits', () => {
    const abbreviation = parse('*[HTML]: HyperText Markup Language\n\nHTML\n');
    abbreviation.id = 'host-root';
    const changedAbbreviation = applyStructuredAstPatch(abbreviation, [{ op: 'replace',
      path: '/children/0/expansion', value: 'New expansion' }]);
    expect(changedAbbreviation.ast.children[1]).toMatchObject({ children: [{ expansion: 'New expansion' }] });
    const link = parse('[foo]: https://a.example "Old"\n\n[foo]\n');
    link.id = 'host-root';
    const changedLink = applyStructuredAstPatch(link, [{ op: 'replace',
      path: '/children/0/tooltip', value: 'New' }]);
    expect(changedLink.ast.children[1]).toMatchObject({ children: [{ tooltip: 'New' }] });
  });
  it('refreshes keyed uses when adjacent text shifts their paths', () => {
    const ast = parse('*[HTML]: Old\n\nA HTML.\n');
    ast.id = 'host-root';
    const result = applyStructuredAstPatch(ast, [
      { op: 'replace', path: '/children/0/expansion', value: 'New' },
      { op: 'add', path: '/children/1/children/0', value: { type: 'text', value: 'B' } },
    ]);
    const use = (result.ast.children[1] as { children: Array<{ type: string; expansion?: string }> })
      .children.find((node) => node.type === 'abbreviation');
    expect(use?.expansion).toBe('New');
    expect(result.ast.id).toBe('host-root');
  });
  it('refreshes caption numbers when adjacent text shifts their paths', () => {
    const ast = parse('![i](a.png)\n^ Figure #: cap\n');
    ast.id = 'host-root';
    const result = applyStructuredAstPatch(ast, [
      { op: 'add', path: '/children/0/caption/children/0/children/1', value: { type: 'text', value: 'Extra ' } },
      { op: 'replace', path: '/children/0/caption/children/0/children/2/n', value: 99 },
    ]);
    const caption = (result.ast.children[0] as { caption: { children: Array<{ children: Array<{ n?: number }> }> } }).caption;
    expect(caption.children[0]!.children[2]!.n).toBe(1);
    expect(result.ast.id).toBe('host-root');
  });
  it('trims a retained terminal text fragment after the writer joins it', () => {
    const ast = parse('A\n');
    ast.id = 'host-root';
    const result = applyStructuredAstPatch(ast, [{ op: 'add', path: '/children/0/children/1',
      value: { type: 'text', value: 'B ', id: 'added' } }]);
    expect(result.source).toBe('AB\n');
    expect(result.ast.children[0]).toMatchObject({ children: [
      { type: 'text', value: 'A' }, { type: 'text', value: 'B', id: 'added' },
    ] });
  });
  it('canonicalizes an unrelated id-free paragraph after a joined heading edit', () => {
    const ast = parse('= Before\n\nA *bold* word.\n');
    const result = applyStructuredAstPatch(ast, [
      { op: 'add', path: '/children/0/children/1', value: { type: 'text', value: ' After', id: 'added' } },
      { op: 'remove', path: '/children/1/children/1' },
    ]);
    expect(result.ast.children[0]).toMatchObject({ children: [
      { type: 'text', value: 'Before' }, { type: 'text', value: ' After', id: 'added' },
    ] });
    expect(result.ast.children[1]).toMatchObject({ children: [{ type: 'text', value: 'A  word.' }] });
    expect(result.ast.children[1]).toEqual(parseForTool(result.source, undefined, false).children[1]);
  });
  it('upgrades Carve 0.1 source to 0.2', () => {
    const result = upgrade('Some text\n# Heading\n');
    expect(result).toMatchObject({ changed: true, value: 'Some text\n\n# Heading\n', writable: true });
    expect(result.records).toEqual(expect.arrayContaining([expect.objectContaining({ entry: 'U-001' })]));
    expect(upgrade('Plain text.\n')).toMatchObject({ changed: false, writable: true });
  });
  it('runs the upgrade in process and reports the 0.1 engine and the check', () => {
    const result = upgrade('# Heading\n\n[Label]\n');
    expect(result.check).toMatch(/^(pass|explained|mismatch)$/);
    expect(result.writable).toBe(result.check !== 'mismatch');
    expect(result.engine01).not.toBe('');
    expect(upgrade('\uFEFFPlain text.\n').value).toBe('\uFEFFPlain text.\n');
  });
  it('rejects oversized input', () => expect(() => validateSource('x'.repeat(MAX_SOURCE_BYTES + 1))).toThrow(/limit/));
});


describe('compatibility receipts', () => {
  it('rejects flattened spans with render losses', () => {
    const source = '|= System |= Limit | < |\n| A | Cold | 20 |\n| ^ | Hot | 10 |\n^ Limits\n';
    const result = compatibilityMatrix(source, ['html', 'markdown', 'github', 'pdf']);
    expect(result.targets.map(target => target.status)).toEqual(['compatible', 'lossy', 'lossy', 'compatible']);
  });
  it('reports the 0.2 engine and the caption losses of the Markdown targets', () => {
    const source = '|= System |= Limit |\n| A | 20 |\n^ Limits\n';
    const result = compatibilityMatrix(source, ['html', 'markdown', 'github', 'pdf']);
    expect(result).toMatchObject({ receiptVersion: 2, source: { format: 'carve', sha256: sha256Text(source) }, versions: { engine: LIB_VERSION, mcp: mcpVersion } });
    expect(result.targets.map(target => target.status)).toEqual(['compatible', 'lossy', 'lossy', 'compatible']);
    expect(result.targets[1]?.losses.map(({ code }) => code)).toStrictEqual(['markdown-caption-flattened']);
    expect(result.targets[3]?.assessmentScope.finalArtifact).toContain('HTML stage only');
  });
});
