import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { deepStrictEqual, ok } from 'node:assert';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Client } from '@modelcontextprotocol/client';
import { StdioClientTransport } from '@modelcontextprotocol/client/stdio';
import { lintRuleNames } from '../dist/lint-rules.js';
import { ruleIds } from '../dist/resources.js';
import { reportRustGap, rustServerOn01 } from './rust-engine-gap.mjs';

// The 0.2 branch keeps the 0.1 cases below as history, while its native
// server compares the pinned 2.0 tree and tool surface directly.
if (readFileSync(new URL('../rust/Cargo.toml', import.meta.url), 'utf8').includes('carve2 = ')) {
  await import('./rust-conformance-v2.mjs');
} else {
if (rustServerOn01()) {
  reportRustGap('rust-conformance');
  process.exit(0);
}

const metadata = JSON.parse(execFileSync('cargo', [
  'metadata', '--manifest-path', 'rust/Cargo.toml', '--format-version=1', '--no-deps',
], { encoding: 'utf8' }));
const target = metadata.target_directory;
const javascriptEngineVersion = JSON.parse(readFileSync(
  new URL('../node_modules/@markup-carve/carve/package.json', import.meta.url), 'utf8',
)).version;
const cargoLock = readFileSync(new URL('../rust/Cargo.lock', import.meta.url), 'utf8');
const rustEngineVersion = cargoLock.match(/\[\[package\]\]\nname = "carve-lang"\nversion = "([^"]+)"/)?.[1];
if (!rustEngineVersion) throw new Error('Could not resolve carve-lang from Cargo.lock.');

const beforeAst = { type: 'document', children: [{ type: 'heading', level: 1, children: [{ type: 'text', value: 'Before' }], attrs: { id: 'Before' } }], srcByteLength: 8 };
const afterAst = { type: 'document', children: [{ type: 'heading', level: 1, children: [{ type: 'text', value: 'After' }], attrs: { id: 'After' } }], srcByteLength: 7 };
const headingPatch = [
  { op: 'replace', path: '/children/0/children/0/value', value: 'After' },
  { op: 'replace', path: '/children/0/attrs/id', value: 'After' },
];
const reversibleHeadingPatch = {
  version: 1,
  forward: [headingPatch[1], headingPatch[0]],
  inverse: [
    { op: 'replace', path: '/children/0/attrs/id', value: 'Before' },
    { op: 'replace', path: '/children/0/children/0/value', value: 'Before' },
  ],
  beforeFingerprint: 'fnv1a64:c95f59fa021c068a',
  afterFingerprint: 'fnv1a64:ee1e68df9e2a18a0',
  changes: [
    { kind: 'replace', path: '/children/0/attrs/id', target: 'heading “Before”', summary: 'Changed id on heading “Before”.' },
    { kind: 'replace', path: '/children/0/children/0/value', target: 'heading “Before”', summary: 'Changed text in heading “Before”.' },
  ],
};
const keyValueBeforeAst = { type: 'document', children: [{ type: 'paragraph', children: [{ type: 'span', children: [{ type: 'text', value: 'x' }], attrs: { keyValues: { type: 'widget', pos: '1' }, order: ['type', 'pos'] } }] }], srcByteLength: 22 };
const keyValueAfterAst = { type: 'document', children: [{ type: 'paragraph', children: [{ type: 'span', children: [{ type: 'text', value: 'x' }], attrs: { keyValues: { type: 'widget', pos: '2' }, order: ['type', 'pos'] } }] }], srcByteLength: 22 };

// No Carve source spells a ruby or a block-holding table cell, so both reach a
// port only as a client-supplied AST - which is exactly where the walk used to
// stop short of them (markup-carve/carve-mcp#60). Three text nodes in the ruby
// case, two in the table case, each with one outside the nested field.
const idAst = { type: 'document', children: [{ type: 'paragraph', children: [{ type: 'text', value: 'Intro' }], attrs: { id: 'intro' } }, { type: 'code_block', content: 'x\n', attrs: { id: 'snippet' } }], srcByteLength: 0 };
const rubyAst = { type: 'document', children: [{ type: 'paragraph', children: [{ type: 'ruby', pairs: [{ base: [{ type: 'text', value: 'base' }], annotation: [{ type: 'text', value: 'anno' }] }] }, { type: 'text', value: 'after' }] }], srcByteLength: 0 };
// One text node in each of the twenty fields the schema puts nodes in, named
// after the field, so a port that drops a field shows which one.
const everyPositionAst = { type: 'document', srcByteLength: 0, children: [{ type: 'admonition', kind: 'note', title: [{ type: 'text', value: 'TITLE' }], children: [{ type: 'paragraph', children: [{ type: 'text', value: 'CHILDREN' }] }] }, { type: 'list', ordered: false, tight: true, items: [{ type: 'list_item', children: [{ type: 'paragraph', children: [{ type: 'text', value: 'ITEMS' }] }] }] }, { type: 'table', rows: [{ type: 'table_row', cells: [{ type: 'table_cell', header: false, children: [{ type: 'text', value: 'CELLS' }] }, { type: 'table_cell', header: false, blocks: [{ type: 'paragraph', children: [{ type: 'text', value: 'BLOCKS' }] }] }] }] }, { type: 'figure', target: { type: 'paragraph', children: [{ type: 'text', value: 'TARGET' }] }, caption: [{ type: 'text', value: 'CAPTION' }], shortCaption: [{ type: 'text', value: 'SHORTCAPTION' }] }, { type: 'block_extension', name: 'org.example.diagram', fallback: { type: 'paragraph', children: [{ type: 'text', value: 'FALLBACK' }] }, payload: { format: 'text/plain', value: 'x' } }, { type: 'paragraph', children: [{ type: 'inline_footnote', inline: [{ type: 'text', value: 'INLINE' }] }, { type: 'inline_extension', name: 'org.example.badge', content: [{ type: 'text', value: 'CONTENT' }] }, { type: 'citation_group', raw: '[@key]', items: [{ type: 'citation', key: 'key', suppressAuthor: false, prefix: [{ type: 'text', value: 'PREFIX' }], locator: [{ type: 'text', value: 'LOCATOR' }], suffix: [{ type: 'text', value: 'SUFFIX' }] }] }, { type: 'substitution', old: [{ type: 'text', value: 'OLD' }], new: [{ type: 'text', value: 'NEW' }] }, { type: 'ruby', pairs: [{ base: [{ type: 'text', value: 'BASE' }], annotation: [{ type: 'text', value: 'ANNOTATION' }] }] }] }] };
const cellBlocksAst = { type: 'document', children: [{ type: 'table', rows: [{ type: 'table_row', cells: [{ type: 'table_cell', header: false, blocks: [{ type: 'paragraph', children: [{ type: 'text', value: 'in cell' }] }] }] }] }, { type: 'paragraph', children: [{ type: 'text', value: 'after' }] }], srcByteLength: 0 };

// CRLF, a non-canonical list marker gap, and characters outside the BMP: the
// engine counts positions in code points, the tool reports UTF-8 bytes.
const blockSource = '# Héllo 😀\r\n\r\nPära 😀 one\r\n\r\n{#steps}\r\n-   item 😀\r\n-   two\r\n\r\n## Sub\r\n\r\nx\r\n\r\n# Next\r\n\r\ntail';

const calls = [
  ['carve_lint_summary', { source: '<b>raw</b>\n' }],
  ['carve_check_targets', { source: '|> 1 | 2 |\n| 3 | 4 |\n', targets:['markdown'] }],
  ['carve_check_targets', { source: '|=> A |\n| 1 |\n|=< B |\n', targets:['markdown'] }],
  ['carve_check_targets', { source: '|= A | B |\n'.repeat(101), targets:['markdown'] }],
  ['carve_check_targets', { source: '|= System |= Limit | < |\n| A | Cold | 20 |\n| ^ | Hot | 10 |\n^ Limits\n', targets:['html','markdown','github','pdf'] }],
  ['carve_check_targets', { source: '| 1 | 2 |\n|= A |= B |\n', targets:['markdown'] }],
  ['carve_check_targets', { source: '|=> A |= B |\n|=< C |= D |\n| 1 | 2 |\n', targets:['markdown'] }],
  ['carve_check_targets', { source: '|= A |= B |\n| 1 | 2 |\n', targets:['ansi'] }],
  ['carve_check_targets', { source: '|=> Wide|<|=~ Last|\n|a|b|c|\n', targets:['markdown'] }],
  ['carve_check_targets', { source: 'é\n:::', targets:['markdown', 'github'] }],

  ['carve_format', { source: '# Hello' }],
  ['carve_render', { source: '# Héllo', target: 'html', preset: 'portable' }],
  ['carve_render', { source: 'Visit https://example.com', target: 'html', extensions: ['autolink'] }],
  ['carve_render', { source: '[x]{samp}', target: 'html', extensions: ['semantic-spans'] }],
  ['carve_render', { source: '[[Some Page]]', target: 'html', extensions: ['wikilinks'] }],
  ['carve_render', { source: '# Mixed', target: 'html', asciiHeadingIds: 'strict', lowercaseHeadingIds: true }],
  ['carve_render', { source: 'Wait...', target: 'plain', smartTypography: 'source' }],
  ['carve_render', { source: '"Wait..." -- it\'s fine', target: 'html', smartTypography: { quotes: false } }],
  ['carve_render', { source: '"Wait..." -- it\'s fine', target: 'plain', smartTypography: false }],
  ['carve_render', { source: '"Wait..." -- it\'s fine', target: 'plain', smartTypography: { quotes: true } }],
  ['carve_render', { source: '`<b>x</b>`{=html}', target: 'html', allowRawHtml: false, sanitizeUrls: true }],
  ['carve_render', { source: '```=latex\nx\n```', target: 'plain' }],
  ['carve_parse', { source: '# Hello' }],
  ['carve_create_ast_patch', { before: beforeAst, after: afterAst }],
  ['carve_select_ast_nodes', { ast: beforeAst, selector: { kind: 'heading-id', value: 'Before' } }],
  ['carve_select_ast_nodes', { ast: beforeAst, selector: { kind: 'ast-path', value: '/children/0' } }],
  ['carve_select_ast_nodes', { ast: idAst, selector: { kind: 'id', value: 'snippet' } }],
  ['carve_select_ast_nodes', { ast: idAst, selector: { kind: 'node-type', value: 'paragraph' } }],
  ['carve_select_ast_nodes', { ast: rubyAst, selector: { kind: 'node-type', value: 'text' } }],
  ['carve_select_ast_nodes', { ast: rubyAst, selector: { kind: 'node-type', value: 'ruby' } }],
  ['carve_select_ast_nodes', { ast: cellBlocksAst, selector: { kind: 'node-type', value: 'text' } }],
  ['carve_select_ast_nodes', { ast: cellBlocksAst, selector: { kind: 'node-type', value: 'paragraph' } }],
  ['carve_select_ast_nodes', { ast: everyPositionAst, selector: { kind: 'node-type', value: 'text' } }],
  ['carve_get_block', { source: blockSource, selector: { kind: 'node-type', value: 'paragraph' } }],
  ['carve_get_block', { source: blockSource, selector: { kind: 'id', value: 'steps' } }],
  ['carve_get_block', { source: blockSource, selector: { kind: 'heading-id', value: 'Héllo-😀' }, scope: 'section' }],
  ['carve_get_block', { source: blockSource, selector: { kind: 'heading-id', value: 'Sub' }, scope: 'section', includeAst: true }],
  ['carve_get_block', { source: blockSource, selector: { kind: 'id', value: 'steps' }, scope: 'section' }],
  ['carve_get_block', { source: blockSource, selector: { kind: 'id', value: 'missing' } }],
  ['carve_get_block', { source: blockSource, selector: { kind: 'ast-path', value: '/children/1/children/0' } }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'ast-path', value: '/children/1' }, text: 'Neü 😀 *text*\r\nsecond line' }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'ast-path', value: '/children/2/items/1/children/0' }, text: 'two 😀 changed', includeSource: true }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'heading-id', value: 'Sub' }, scope: 'section', text: '## Sub\r\n\r\nnew body\r\n\r\nmore' }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'id', value: 'steps' }, text: '-   item 😀\r\n-   two\r\n-   three' }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'ast-path', value: '/children/1' }, text: '## Heading now' }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'ast-path', value: '/children/1' }, text: 'Para\n\n:::\nunclosed' }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'ast-path', value: '/children/1' }, text: 'Para\n\n```' }],
  ['carve_replace_source', { source: '*bold* tail', selector: { kind: 'ast-path', value: '/children/0/children/0' }, text: '*new*\n\n' }],
  ['carve_replace_source', { source: '*bold* tail', selector: { kind: 'ast-path', value: '/children/0/children/0' }, text: '*new* `' }],
  ['carve_replace_source', { source: '- a\n- b', selector: { kind: 'ast-path', value: '/children/0/items/0/children/0' }, text: 'a2\n' }],
  ['carve_replace_source', { source: 'Old\n\n# Next', selector: { kind: 'ast-path', value: '/children/0' }, text: 'New\n\n{#changed}' }],
  ['carve_replace_source', { source: '*bold*\n\nTail', selector: { kind: 'ast-path', value: '/children/0/children/0' }, text: '*new*\n\nExtra' }],
  ['carve_replace_source', { source: '*bold* tail', selector: { kind: 'ast-path', value: '/children/0/children/0' }, text: '*new*' }],
  ['carve_replace_source', { source: '- a\n- b\n\nAfter\n', selector: { kind: 'ast-path', value: '/children/0/items/1/children/0' }, text: 'b2\n' }],
  ['carve_replace_source', { source: ':::\nBody', selector: { kind: 'node-type', value: 'paragraph' }, text: 'Changed body' }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'ast-path', value: '/children/1' }, text: 'x', expectedSha256: '0'.repeat(64) }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'ast-path', value: '/children/1' }, text: 'Pära 😀 one' }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'node-type', value: 'paragraph' }, text: 'x' }],
  ['carve_replace_source', { source: blockSource, selector: { kind: 'id', value: 'steps' }, scope: 'section', text: 'x' }],
  ['carve_plan_ast_edit', { source: '# Before', selector: { kind: 'heading-id', value: 'Before' }, edit: { kind: 'replace-text', text: 'After' } }],
  ['carve_plan_ast_edit', { source: '{#intro}\nOpening.\n\n{#box}\n::: note\nInside.\n:::\n', selector: { kind: 'id', value: 'intro' }, edit: { kind: 'replace-text', text: 'Rewritten.' } }],
  ['carve_plan_ast_edit', { source: '# Before', selector: { kind: 'heading-id', value: 'Before' }, edit: { kind: 'rename-heading-id', id: 'intro' } }],
  ['carve_plan_ast_edit', { source: '# Title\n\nBody', selector: { kind: 'node-type', value: 'paragraph' }, edit: { kind: 'delete-node' } }],
  ['carve_plan_ast_edit', { source: '# Title\n\nBody', selector: { kind: 'node-type', value: 'paragraph' }, edit: { kind: 'replace-node', node: { type: 'paragraph', children: [{ type: 'text', value: 'New' }] } } }],
  ['carve_plan_ast_edit', { source: '# Title', selector: { kind: 'heading-id', value: 'Title' }, edit: { kind: 'insert-after', node: { type: 'paragraph', children: [{ type: 'text', value: 'New' }] } } }],
  ['carve_plan_ast_edit', { source: '# Title', selector: { kind: 'heading-id', value: 'Title' }, edit: { kind: 'insert-before', node: { type: 'paragraph', children: [{ type: 'text', value: 'New' }] } } }],
  ['carve_plan_ast_edit', { source: '# A\n\n# B', selector: { kind: 'node-type', value: 'heading' }, edit: { kind: 'delete-node' } }],
  ['carve_plan_ast_edit', { source: '# A', selector: { kind: 'heading-id', value: 'missing' }, edit: { kind: 'delete-node' } }],
  ['carve_plan_ast_edit', { source: '# A\n\n# B', selector: { kind: 'heading-id', value: 'A' }, edit: { kind: 'rename-heading-id', id: 'B' } }],
  ['carve_plan_ast_edit', { source: 'Text[^a]\n\n[^a]: Note\n', selector: { kind: 'footnote-label', value: 'a' }, edit: { kind: 'delete-node' } }],
  ['carve_plan_ast_edit', { source: 'Body', selector: { kind: 'node-type', value: 'paragraph' }, edit: { kind: 'replace-text', text: 'a\n\nb' } }],
  ['carve_plan_ast_edit', { source: '# A\n\nBody', selector: { kind: 'node-type', value: 'paragraph' }, edit: { kind: 'rename-heading-id', id: 'A' } }],
  ['carve_plan_ast_edit', { source: '# A', selector: { kind: 'heading-id', value: 'A' }, edit: { kind: 'delete-node', text: 'ignored' } }],
  ['carve_plan_ast_edit', { source: '# A', selector: { kind: 'heading-id', value: 'A' }, edit: { kind: 'replace-text', text: 'A' } }],
  ['carve_plan_ast_edit', { source: '# A\n\n# B', selector: { kind: 'heading-id', value: 'B' }, edit: { kind: 'rename-heading-id', id: 'A' }, then: [{ selector: { kind: 'heading-id', value: 'A' }, edit: { kind: 'rename-heading-id', id: 'C' } }] }],
  ['carve_plan_ast_edit', { source: '{#same}\n# A\n\n{#same}\n# B\n\nBody', selector: { kind: 'node-type', value: 'paragraph' }, edit: { kind: 'replace-text', text: 'Updated' } }],
  ['carve_plan_ast_edit', { source: 'One\n\nTwo\n\nThree', selector: { kind: 'ast-path', value: '/children/0' }, edit: { kind: 'delete-node' }, then: [{ selector: { kind: 'ast-path', value: '/children/2' }, edit: { kind: 'delete-node' } }] }],
  ['carve_plan_ast_edit', { source: '# A', selector: { kind: 'heading-id', value: 'A' }, edit: { kind: 'replace-text', text: 'B' }, then: [{ selector: { kind: 'ast-path', value: '/children/0/children/0' }, edit: { kind: 'delete-node' } }] }],
  ['carve_plan_ast_edit', { source: 'Text[^a]\n\n[^a]: Note\n', selector: { kind: 'ast-path', value: '/children/0' }, edit: { kind: 'replace-node', node: { type: 'paragraph', children: [{ type: 'text', value: 'Text' }] } }, then: [{ selector: { kind: 'footnote-label', value: 'a' }, edit: { kind: 'delete-node' } }] }],
  ['carve_create_reversible_ast_patch', { before: beforeAst, after: afterAst }],
  ['carve_create_reversible_ast_patch', { before: keyValueBeforeAst, after: keyValueAfterAst }],
  ['carve_apply_reversible_ast_patch', { source: '# Before', patch: reversibleHeadingPatch, inverse: false }],
  ['carve_apply_reversible_ast_patch', { source: '# After', patch: reversibleHeadingPatch, inverse: true }],
  ['carve_apply_reversible_ast_patch', { source: '# Before', patch: reversibleHeadingPatch, inverse: false, includeAst: true }],
  ['carve_apply_reversible_ast_patch', { source: '# Before', patch: { ...reversibleHeadingPatch, forward: [] }, inverse: false }],
  ['carve_apply_reversible_ast_patch', { source: '# Before', patch: { ...reversibleHeadingPatch, inverse: [] }, inverse: false }],
  ['carve_apply_ast_patch', { ast: beforeAst, operations: headingPatch }],
  ['carve_apply_ast_patch', { ast: beforeAst, operations: [{ op: 'move', path: '/children/0', value: true }] }],
  ['carve_migrate', { source: '<strong>Hello</strong>', format: 'html' }],
  ['carve_migrate', { source: '[b]Hello[/b]', format: 'bbcode' }],
  ['carve_migrate', { source: 'a'.repeat(300_000), format: 'bbcode' }],
  ['carve_migrate', { source: '==marked==', format: 'markdown', markdownDialect: { highlight: true } }],
  ['carve_migrate', { source: '^[note]', format: 'markdown' }],
  ['carve_migrate', { source: 'a\n', format: 'markdown' }],
  ['carve_migrate', { source: 'a', format: 'markdown' }],
  ['carve_migrate', { source: 'a\r\n', format: 'markdown' }],
  ['carve_migrate', { source: '# H\n', format: 'markdown' }],
  ['carve_migrate', { source: '- a\n- b\n', format: 'markdown' }],
  ['carve_migrate', { source: 'a\n\n', format: 'markdown' }],
  ['carve_migrate', { source: 'a\n\n\n', format: 'markdown' }],
  ['carve_migrate', { source: 'a\r\n\r\n', format: 'markdown' }],
  ['carve_migrate', { source: '\n\n', format: 'markdown' }],
  ['carve_migrate', { source: '| A | B |\n| --- | --- |\n| a | b |\n', format: 'markdown' }],
  ['carve_migrate', { source: '```\ncode\n```\n', format: 'markdown' }],
  ['carve_migrate', { source: '> quoted\n', format: 'markdown' }],
  ['carve_migrate', { source: '^power^', format: 'markdown', markdownDialect: { superscript: true } }],
  ['carve_migrate', { source: '$x+y$', format: 'markdown', markdownDialect: { math: true } }],
  ['carve_migrate', { source: '*[HTML]: language', format: 'markdown', markdownDialect: { abbreviations: true } }],
  ['carve_migrate', { source: '::: note\nbody\n:::', format: 'markdown', markdownDialect: { fencedDivs: true } }],
  ['carve_migrate', { source: '[text]{.class}', format: 'markdown', markdownDialect: { attributes: true } }],
  ['carve_migrate', { source: '`==literal==` and ==marked==', format: 'markdown', markdownDialect: { highlight: true } }],
  ['carve_migrate', { source: '```text\n==literal== and $x$\n```', format: 'markdown', markdownDialect: { highlight: true, math: true } }],
  ['carve_migrate', { source: '*[HTML]: language\n\nHTML', format: 'markdown' }],
  ['carve_migrate', { source: '::: note\nbody\n:::', format: 'markdown' }],
  ['carve_migrate', { source: '[text]{.class}', format: 'markdown' }],
  ['carve_migrate', { source: '`code` and **strong**', format: 'markdown' }],
  ['carve_migrate', { source: '# H\n\n- a\n- b\n', format: 'markdown' }],
  ['carve_migrate', { source: '==x==\n', format: 'markdown', markdownDialect: { highlight: true } }],
  ['carve_migrate', { source: '_a_ and *b*\n', format: 'djot' }],
  ['carve_lint', { source: 'é\n:::' }],
  ['carve_lint', { source: '😀 @person and #12', platforms: ['github'] }],
  ['carve_lint', { source: '`@person #12`', platforms: ['github'] }],
  ['carve_lint', { source: '@person\n:::', platforms: ['github'] }],
  ['carve_diagnose_and_fix', { source: ':::\nBody' }],
  ['carve_diagnose_and_fix', { source: ':::\nBody', applyFixIds: ['unclosed-container-fence:0:3:0'] }],
  ['carve_render', { source: '# Hello', target: 'markdown' }],
  ['carve_render', { source: '# Hello', target: 'ansi' }],
  ['carve_check_targets', { source: '# Hello', targets: ['html', 'github'] }],
  ['carve_check_targets', { source: '```=latex\nx\n```', targets: ['markdown', 'plain', 'ansi', 'wordpress', 'pdf'] }],
  // A denied URL scheme is reported, not silently swallowed, and the element
  // keeps its blanked destination rather than collapsing to its text. An
  // explicitly set link policy diverged from the implicit default on both
  // counts and nothing here could see it (carve-mcp#76).
  ['carve_render', { source: '[x](javascript:alert(1))\n\n<javascript:alert(1)>\n\n![a](javascript:alert(1))\n', target: 'html' }],
  ['carve_render', { source: '[x](javascript:alert(1))\n', target: 'markdown' }],
  ['carve_render', { source: '[x](javascript:alert(1))\n', target: 'ansi' }],
  ['carve_check_targets', { source: '[x](javascript:alert(1))\n\n<javascript:alert(1)>\n\n![a](javascript:alert(1))\n', targets: ['html', 'markdown', 'plain', 'ansi'] }],
  ['carve_render', { source: '# HéLLo', target: 'html', preset: 'portable', lowercaseHeadingIds: false }],
  ['carve_render', { source: '`raw`{=latex}', target: 'plain', maxRenderLosses: 0 }],
  ['carve_render', { source: '`raw`{=latex}', target: 'plain', strictLosses: true }],
  ['carve_render', { source: '`<b>x</b>`{=html}', target: 'html', allowRawHtml: true }],
  ['carve_render', { source: '# Hello', target: 'plain', preset: 'static-html' }],
  ['carve_render', { source: '[x]{samp}', target: 'plain', extensions: ['semantic-spans'] }],
  ['carve_migrate', { source: '<b>x</b>', format: 'html', markdownDialect: {} }],
  ['carve_lint', { source: 'x'.repeat(1_000_001) }],
];

function localRef(schema, ref) {
  return ref?.startsWith('#/$defs/') ? schema.$defs?.[ref.slice('#/$defs/'.length)] : undefined;
}

function schemaNode(root, raw) {
  const options = raw.anyOf?.filter((item) => item.type !== 'null');
  const selected = options?.length === 1 ? options[0] : raw;
  const node = selected.$ref ? { ...localRef(root, selected.$ref), ...selected, $ref: undefined } : selected;
  // A union compares member by member: Node lists it inline, schemars behind a $ref.
  const union = node.anyOf?.filter((item) => item.type !== 'null');
  if (union && union.length > 1) {
    return { anyOf: union.map((item) => schemaNode(root, item)), description: raw.description ?? node.description };
  }
  const type = Array.isArray(node.type) ? node.type.filter((item) => item !== 'null')[0] : node.type;
  return {
    type,
    enum: node.enum,
    description: raw.description ?? node.description,
    minimum: node.minimum,
    maximum: node.maximum,
    maxItems: node.maxItems,
    additionalProperties: node.additionalProperties === undefined ? undefined : Boolean(node.additionalProperties),
    required: node.required ? [...node.required].sort() : undefined,
    properties: node.properties && Object.keys(node.properties).length ? Object.fromEntries(
      Object.entries(node.properties).map(([name, property]) => [name, schemaNode(root, property)]),
    ) : undefined,
    items: node.items ? schemaNode(root, node.items) : undefined,
  };
}

function schemaContract(schema) {
  return schemaNode(schema, schema);
}

function outputSchemaContract(schema) {
  const root = schemaNode(schema, schema);
  return {
    type: root.type,
    required: root.required,
    properties: Object.fromEntries(Object.entries(root.properties ?? {}).map(([name, value]) => [name, { type: value.type }])),
  };
}

function normalizedResource(text) {
  return text.replace(/The server engine is [\s\S]+?independent\./,
    'The server engine version is reported independently.').replace(
    /specification ([^\s]+) and the (?:JavaScript|Rust) engine [^\n]+\./,
    'specification $1 and the active engine.',
  );
}

async function results(command, args, engineVersion) {
  const client = new Client({ name: 'rust-conformance', version: '0.1.0' });
  await client.connect(new StdioClientTransport({ command, args, stderr: 'pipe' }));
  try {
    const tools = await client.listTools();
    const output = [];
    for (const [name, callArgs] of calls) {
      const result = await client.callTool({ name, arguments: callArgs });
      const isError = result.isError ?? false;
      output.push({ name, isError, ...(isError ? {} : { text: result.content[0]?.text }), value: result.structuredContent ?? JSON.parse(result.content[0].text) });
    }
    const resources = await client.listResources();
    const templates = await client.listResourceTemplates();
    const completions = [];
    for (const [uri, name, value] of [
      ['carve://rules/{ruleId}', 'ruleId', 'CARVE-P12-04'],
      ['carve://lint-rules/{ruleName}', 'ruleName', 'unclosed'],
    ]) {
      completions.push(await client.complete({
        ref: { type: 'ref/resource', uri }, argument: { name, value },
      }));
    }
    const read = {};
    const resourceUris = [
      'carve://guide',
      'carve://rules',
      ...ruleIds.map((id) => `carve://rules/${id}`),
      ...lintRuleNames.map((name) => `carve://lint-rules/${name}`),
    ];
    for (const uri of resourceUris) {
      const response = await client.readResource({ uri });
      const text = response.contents[0].text;
      if ((uri === 'carve://guide' || uri === 'carve://rules') && !text.includes(engineVersion)) {
        throw new Error(`${uri} does not report engine version ${engineVersion}.`);
      }
      read[uri] = normalizedResource(text);
    }
    const resourceErrors = [];
    for (const uri of ['carve://rules/carve-nope-999', 'carve://lint-rules/nope', 'carve://nope']) {
      try { await client.readResource({ uri }); }
      catch (error) { resourceErrors.push({ code: error.code, message: error.message }); }
    }
    return {
      capabilities: Object.keys(client.getServerCapabilities() ?? {}).sort(),
      tools: tools.tools.map(({ name, title, description, annotations, inputSchema, outputSchema }) => ({
        name, title, description, annotations, inputSchema: schemaContract(inputSchema), outputSchema: outputSchemaContract(outputSchema),
      })).sort((a, b) => a.name.localeCompare(b.name)),
      prompts: (await client.listPrompts()).prompts.map(({ name, title, description }) => ({ name, title, description })),
      resources: resources.resources.map(({ uri, name, title, description, mimeType }) => (
        { uri, name, title, description, mimeType }
      )),
      templates: templates.resourceTemplates.map(({ uriTemplate, name, title, description, mimeType }) => (
        { uriTemplate, name, title, description, mimeType }
      )),
      completions,
      resourceErrors,
      read,
      output,
    };
  } finally {
    await client.close();
  }
}

const typescript = await results(process.execPath, ['dist/index.js'], javascriptEngineVersion);
const rust = await results(`${target}/debug/carve-mcp-rs`, [], rustEngineVersion);
// Receipt versions record the installed engine. Pins legitimately differ across servers.
for (const result of [rust, typescript]) {
  for (const call of result.output) {
    if (call.name === 'carve_check_targets' && call.value?.versions?.engine) {
      call.value.versions.engine = '<engine version>';
    }
  }
}
try {
  deepStrictEqual(rust, typescript);
} catch (error) {
  for (const key of Object.keys(typescript)) {
    try { deepStrictEqual(rust[key], typescript[key]); }
    catch {
      if (Array.isArray(typescript[key])) {
        const index = typescript[key].findIndex((value, index) => {
          try { deepStrictEqual(rust[key][index], value); return false; } catch { return true; }
        });
        console.error(`Parity mismatch in ${key}[${index}]:`, JSON.stringify({
          typescript: typescript[key][index], rust: rust[key][index],
        }, null, 2));
      } else {
        console.error(`Parity mismatch in ${key}.`);
      }
    }
  }
  throw new Error('TypeScript and Rust MCP conformance results differ.', { cause: error });
}

/**
 * Neither server may be asked to emit a denied scheme (carve-mcp#78): the
 * destination is blanked at either setting of `sanitizeUrls`, and the switch
 * selects only whether the denial is reported as a render loss. Both sides are
 * pinned to the same answer here rather than compared against each other, so
 * restoring the pass-through in either server fails this assertion instead of
 * drifting.
 */
async function deniedRender(command, args, sanitizeUrls) {
  const client = new Client({ name: 'denied', version: '0.1.0' });
  await client.connect(new StdioClientTransport({ command, args, stderr: 'pipe' }));
  try {
    const result = await client.callTool({
      name: 'carve_render',
      arguments: { source: '[x](javascript:alert(1))\n', target: 'html', sanitizeUrls },
    });
    const value = result.structuredContent ?? JSON.parse(result.content[0].text);
    return { value: value.value, codes: value.losses.map(({ code }) => code), totalLosses: value.totalLosses };
  } finally {
    await client.close();
  }
}

for (const [server, command, args] of [
  ['Node', process.execPath, ['dist/index.js']],
  ['Rust', `${target}/debug/carve-mcp-rs`, []],
]) {
  deepStrictEqual(
    await deniedRender(command, args, true),
    { value: '<p><a href="">x</a></p>', codes: ['destination-denied'], totalLosses: 1 },
    `The ${server} server stopped blanking and reporting a denied destination.`,
  );
  deepStrictEqual(
    await deniedRender(command, args, false),
    { value: '<p><a href="">x</a></p>', codes: [], totalLosses: 0 },
    `The ${server} server treats sanitizeUrls: false as more than a reporting switch; see carve-mcp#78.`,
  );
}

// The write round trip restores mixed.crv, so both servers see the same file.
const mixedSource = '# Mixed   \n\nIntro   \n\n\n- one\n-  two\n';
const mixedEdited = '- one\n-  two\n-  three';
const mixedResult = mixedSource.replace('- one\n-  two', mixedEdited);
const sha256 = (text) => createHash('sha256').update(text, 'utf8').digest('hex');

async function workspaceResults(command, args) {
  const client = new Client({ name: 'rust-workspace-conformance', version: '0.1.0' });
  await client.connect(new StdioClientTransport({ command, args, stderr: 'pipe' }));
  try {
    const names = (await client.listTools()).tools.map((tool) => tool.name).filter((name) => name.includes('workspace') || name.includes('file') || name === 'carve_prepare_edit').sort();
    const schemas = (await client.listTools()).tools.filter(({ name }) => ['carve_get_block', 'carve_replace_source', 'carve_plan_ast_edit', 'carve_apply_reversible_ast_patch'].includes(name))
      .map(({ name, inputSchema, annotations }) => ({ name, annotations, inputSchema: schemaContract(inputSchema) })).sort((a, b) => a.name.localeCompare(b.name));
    const output = [];
    const calls = [
      ['carve_workspace_info', {}],
      ['carve_list_files', { rootIndex: 0 }],
      ['carve_review_workspace', { rootIndex: 0 }],
      ['carve_read_file', { rootIndex: 0, path: 'index.crv' }],
      ['carve_prepare_edit', { rootIndex: 0, path: 'index.crv' }],
      ['carve_prepare_workspace_edits', { rootIndex: 0, maxDiffBytes: 1000 }],
      ['carve_get_block', { rootIndex: 0, path: 'mixed.crv', selector: { kind: 'node-type', value: 'list' } }],
      ['carve_get_block', { rootIndex: 0, path: 'mixed.crv', selector: { kind: 'heading-id', value: 'Mixed' }, scope: 'section' }],
      ['carve_get_block', { rootIndex: 0, path: 'mixed.crv', source: '# x', selector: { kind: 'node-type', value: 'list' } }],
      ['carve_get_block', { rootIndex: 0, path: 'notes.md', selector: { kind: 'node-type', value: 'list' } }],
      ['carve_plan_ast_edit', { rootIndex: 0, path: 'mixed.crv', selector: { kind: 'heading-id', value: 'Mixed' }, edit: { kind: 'replace-text', text: 'Renamed' } }],
      ['carve_replace_source', { rootIndex: 0, path: 'mixed.crv', selector: { kind: 'node-type', value: 'list' }, text: '- one\n-  two\n-   three' }],
      ['carve_replace_source', { rootIndex: 0, path: 'mixed.crv', selector: { kind: 'node-type', value: 'list' }, text: '- one', dryRun: false }],
      ['carve_replace_source', { source: '# x\n\ny', selector: { kind: 'node-type', value: 'paragraph' }, text: 'z', expectedSha256: '0'.repeat(64), dryRun: false }],
      ...(names.includes('carve_write_file') ? [
        ['carve_replace_source', { rootIndex: 0, path: 'mixed.crv', selector: { kind: 'node-type', value: 'list' }, text: mixedEdited, expectedSha256: sha256(mixedSource), dryRun: false }],
        ['carve_replace_source', { rootIndex: 0, path: 'mixed.crv', selector: { kind: 'node-type', value: 'list' }, text: '- one\n-  two', expectedSha256: sha256(mixedResult), dryRun: false }],
      ] : []),
      ['carve_apply_reversible_ast_patch', { rootIndex: 0, path: 'index.crv', patch: { version: 1, forward: [], inverse: [], beforeFingerprint: 'fnv1a64:0000000000000000', afterFingerprint: 'fnv1a64:0000000000000000' } }],
    ];
    if (names.includes('carve_write_file')) calls.push(['carve_write_file', { rootIndex: 0, path: 'new.crv', content: '# New', dryRun: true }]);
    for (const [name, arguments_] of calls) {
      const result = await client.callTool({ name, arguments: arguments_ });
      output.push({ name, isError: result.isError ?? false, value: result.structuredContent ?? JSON.parse(result.content[0].text) });
    }
    return { names, schemas, output };
  } finally {
    await client.close();
  }
}

function normalizeEquivalentDiffs(result) {
  const normalized = structuredClone(result);
  for (const call of normalized.output) {
    if (call.name === 'carve_review_workspace') {
      // The reviewed-edit workflow's supplemental include receipt is currently
      // exposed by the Node server only; parity still checks shared findings.
      delete call.value?.includeAdjustments;
      if (call.value?.checks) delete call.value.checks.suppressedIncludeWarnings;
    }
    // The servers report their actual engine pins, which need not be the same release.
    if (call.value?.versions?.engine) call.value.versions.engine = '<engine version>';
    if (typeof call.value?.unifiedDiff === 'string' && call.value.unifiedDiff) {
      call.value.unifiedDiff = `<valid diff; truncated=${Boolean(call.value.diffTruncated)}>`;
    }
    for (const item of call.value?.items ?? []) {
      if (typeof item.unifiedDiff === 'string' && item.unifiedDiff) {
        item.unifiedDiff = `<valid diff; truncated=${Boolean(item.diffTruncated)}>`;
      }
    }
  }
  return normalized;
}

async function profileToolNames(command, baseArgs, profile) {
  const client = new Client({ name: 'profile-conformance', version: '0.1.0' });
  await client.connect(new StdioClientTransport({ command, args: [...baseArgs, '--tool-profile', profile], stderr: 'pipe' }));
  try { return (await client.listTools()).tools.map(({ name }) => name).sort(); }
  finally { await client.close(); }
}

async function includeWarning(command, args) {
  const client = new Client({ name: 'include-warning-conformance', version: '0.1.0' });
  await client.connect(new StdioClientTransport({ command, args, stderr: 'pipe' }));
  try {
    const result = await client.callTool({
      name: 'carve_render',
      arguments: {
        source: 'Intro.\n{{ absent.crv }}\n',
        target: 'html',
        includeRootIndex: 0,
        sourcePath: 'docs/main.crv',
      },
    });
    const value = result.structuredContent ?? JSON.parse(result.content[0].text);
    return value.includes.warnings[0];
  } finally {
    await client.close();
  }
}

async function includeToolResults(command, args) {
  const client = new Client({ name: 'include-tool-conformance', version: '0.1.0' });
  await client.connect(new StdioClientTransport({ command, args, stderr: 'pipe' }));
  try {
    const calls = [
      ['carve_render', { source: '{{ src/server.js @region:start @code:js }}\n', target: 'html', includeRootIndex: 0 }],
      ['carve_render', { source: '{{ src/server.js }}\n', target: 'plain', includeRootIndex: 0 }],
      ['carve_render', { source: '{{ src/server.js @code:js }}\n\n{{ src/server.js }}\n', target: 'plain', includeRootIndex: 0 }],
      ['carve_render', { source: '{{ .secret.js @code }}\n', target: 'plain', includeRootIndex: 0 }],
      ['carve_parse', { source: '{{ src/server.js @region:start @code:js }}\n', positions: false, includeRootIndex: 0 }],
      ['carve_lint', { source: '\u{1F600} intro\n\n{{ docs/child.crv }}\n', includeRootIndex: 0, sourcePath: 'index.crv' }],
      ['carve_lint', { source: '\u{1F600}\u{1F600} {{ absent.crv }}\n\n{{ docs/child.crv }}\n', includeRootIndex: 0 }],
      ['carve_lint', { source: '{{ docs/child.crv @region:part }}\n', includeRootIndex: 0 }],
      ['carve_lint', { source: '{{ docs/child.crv }}\n', includeRootIndex: 0, platforms: ['github'] }],
      ['carve_lint', { source: '{{ src/server.js }}\n', includeRootIndex: 0 }],
      ['carve_lint', { source: '{{ docs/child.crv }}\n' }],
    ];
    const output = [];
    for (const [name, arguments_] of calls) {
      const result = await client.callTool({ name, arguments: arguments_ });
      const value = result.structuredContent ?? JSON.parse(result.content[0].text);
      // Engine-owned lint wording differs between carve-js and carve-lang; the
      // include and platform findings are worded by code both servers share.
      for (const warning of name === 'carve_lint' ? value.warnings ?? [] : []) {
        if (!/^(include|platform)-/.test(warning.rule)) { delete warning.message; delete warning.data; }
      }
      output.push({ name, isError: result.isError ?? false, value });
    }
    return output;
  } finally {
    await client.close();
  }
}

const includeRoot = mkdtempSync(join(tmpdir(), 'carve-mcp-include-conformance-'));
try {
  mkdirSync(join(includeRoot, 'src'));
  mkdirSync(join(includeRoot, 'docs'));
  writeFileSync(join(includeRoot, 'src', 'server.js'), 'const hidden = 1;\n// #region start\nexport const shown = 2;\n// #endregion\n');
  writeFileSync(join(includeRoot, '.secret.js'), 'SECRET\n');
  writeFileSync(join(includeRoot, 'docs', 'child.crv'), '\u{1F600} x\n\n%% #region part\n\u{1F600} See [x][missing] and @someone.\n%% #endregion\n\n{{ nested-absent.crv }}\n');
  const typescriptIncludes = await includeToolResults(process.execPath, ['dist/index.js', '--root', includeRoot]);
  const rustIncludes = await includeToolResults(`${target}/debug/carve-mcp-rs`, ['--root', includeRoot]);
  deepStrictEqual(rustIncludes, typescriptIncludes);
  ok(typescriptIncludes[0].value.value.includes('export const shown = 2;'), 'A @code region of a source file stopped rendering.');
  ok(typescriptIncludes[1].value.value.includes('{{ src/server.js }}'), 'A text include of a source file was spliced.');
  ok(!typescriptIncludes[3].value.value.includes('SECRET'), 'A hidden source file was read for a @code include.');
  ok(typescriptIncludes[5].value.warnings.some(({ rule, file }) => rule === 'unresolved-reference-link' && file === 'docs/child.crv'), 'carve_lint stopped linting included content.');
} finally {
  rmSync(includeRoot, { recursive: true, force: true });
}

for (const profile of ['review', 'convert', 'structure', 'workspace', 'all']) {
  deepStrictEqual(
    await profileToolNames(`${target}/debug/carve-mcp-rs`, [], profile),
    await profileToolNames(process.execPath, ['dist/index.js'], profile),
  );
}

const workspaceRoot = mkdtempSync(join(tmpdir(), 'carve-mcp-conformance-'));
try {
  mkdirSync(join(workspaceRoot, 'docs'));
  mkdirSync(join(workspaceRoot, 'archive'));
  // The nested-heading anchor keeps a one-sided fix to either heading-id walk
  // from passing: it resolves only when the walk reaches `list_item.children`.
  writeFileSync(join(workspaceRoot, 'index.crv'), '# Home\n\n[Guide](docs/guide.crv#Guide)\n[Nested](docs/guide.crv#Nested)\n[Missing](docs/missing.crv)\n');
  writeFileSync(join(workspaceRoot, 'docs', 'guide.crv'), '# Guide\n\n- # Nested\n');
  writeFileSync(join(workspaceRoot, 'stale.crv'), Array.from({ length: 100 }, (_, index) => `line ${index}   `).join('\n'));
  writeFileSync(join(workspaceRoot, 'mixed.crv'), mixedSource);
  writeFileSync(join(workspaceRoot, 'archive', 'old.crv'), '# Old\n');
  const configuration = join(workspaceRoot, 'carve-mcp.json');
  writeFileSync(configuration, JSON.stringify({ roots: ['.'], review: { exclude: ['archive'], maxDepth: 8, limit: 100 } }));
  const rustIncludeWarning = await includeWarning(`${target}/debug/carve-mcp-rs`, ['--config', configuration]);
  const typescriptIncludeWarning = await includeWarning(process.execPath, ['dist/index.js', '--config', configuration]);
  deepStrictEqual(rustIncludeWarning, typescriptIncludeWarning);
  deepStrictEqual(rustIncludeWarning, {
    rule: 'include-unresolved',
    message: 'Include "absent.crv" could not be resolved.',
    line: 2,
    column: 1,
    file: 'docs/main.crv',
  });
  for (const profile of ['review', 'convert', 'structure', 'workspace', 'all']) {
    const rootArgs = ['--root', workspaceRoot, '--allow-write'];
    const rustNames = await profileToolNames(`${target}/debug/carve-mcp-rs`, rootArgs, profile);
    const typescriptNames = await profileToolNames(process.execPath, ['dist/index.js', ...rootArgs], profile);
    const knownTypeScriptOnly = ['workspace', 'all'].includes(profile) ? ['carve_reference_graph', 'carve_reviewed_edit', 'carve_undo_reviewed_edit'] : [];
    deepStrictEqual(typescriptNames.filter((name) => !rustNames.includes(name)), knownTypeScriptOnly);
    deepStrictEqual(rustNames, typescriptNames.filter((name) => !knownTypeScriptOnly.includes(name)));
  }
  const typescriptWorkspace = await workspaceResults(process.execPath, ['dist/index.js', '--config', configuration, '--allow-write']);
  const rustWorkspace = await workspaceResults(`${target}/debug/carve-mcp-rs`, ['--config', configuration, '--allow-write']);
  ok(!typescriptWorkspace.output.find(({ name }) => name === 'carve_list_files').value.files.includes('archive/old.crv'));
  ok(typescriptWorkspace.output.find(({ name }) => name === 'carve_prepare_workspace_edits').value.items
    .find(({ path }) => path === 'stale.crv').diffTruncated);
  // Different line-diff engines may choose different but equivalent hunks.
  // All other fields, including truncation, remain byte-for-byte conformant.
  deepStrictEqual(normalizeEquivalentDiffs(rustWorkspace), normalizeEquivalentDiffs(typescriptWorkspace));
} finally {
  rmSync(workspaceRoot, { recursive: true, force: true });
}
}
