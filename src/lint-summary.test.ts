import { describe, expect, it } from 'vitest';
import { lintSummary } from './lint-rules.js';

describe('compact lint summary', () => {
  it('groups rules, names clauses and caps positions', () => {
    const warnings = Array.from({ length: 10 }, (_, index) => ({
      rule: 'bare-html-tag', message: 'Use a raw HTML block if intended.', line: index + 1, column: 2,
    }));
    const text = lintSummary(warnings);
    expect(text).toContain('10 lint findings across 1 rule.');
    expect(text).toContain('bare-html-tag (10) [C2-I-073, C2-I-124, C2-B-116]');
    expect(text).toContain('Fix: use a raw HTML block if markup is intended.');
    expect(text).toContain('8:2, +2 more');
    expect(text).not.toContain('9:2');
  });

  it('reports an empty result and a rule cap', () => {
    expect(lintSummary([])).toBe('No lint findings.');
    const warnings = Array.from({ length: 30 }, (_, index) => ({
      rule: `rule-${index}`, message: 'Change the source.', line: 1, column: 1,
    }));
    expect(lintSummary(warnings)).toContain('Truncated: 10 rules omitted.');
  });

  it('keeps a remedy after a long dynamic value', () => {
    const text = lintSummary([{ rule: 'duplicate-id', message: `${'x'.repeat(200)}. Change one id.`, line: 1, column: 1 }]);
    expect(text).toContain('Change one id.');
    expect(text.length).toBeLessThan(4000);
  });
  it('keeps the remedy and valid Unicode for long references', () => {
    const text = lintSummary([{ rule: 'broken-crossref', message: `Cross-reference ${'😀'.repeat(100)} is broken. Link to it with [text](#target).`, line: 3, column: 1 }]);
    expect(text).toContain('Point the cross-reference at an existing heading or numbered caption.');
    expect(text).not.toContain('\uFFFD');
  });
  it('does not mistake the noun include for an instruction', () => {
    const text = lintSummary([{ rule: 'include-no-resolver', message: 'Include "chapter.crv" was not expanded: no include resolver is configured.', line: 1, column: 1 }]);
    expect(text).toContain('Fix: Configure an include resolver or remove the directive.');
  });
  it('gives usable guidance for an empty footnote and missing image alt text', () => {
    const footnote = lintSummary([{ rule: 'empty-reference-definition', message: '', line: 1, column: 1 }]);
    expect(footnote).toContain('nonempty link destination or footnote body');
    const image = lintSummary([{ rule: 'a11y/image-alt', message: '', line: 1, column: 1 }]);
    expect(image).toContain('Add meaningful alt text to the image.');
  });
  it('uses trusted guidance and keeps included file names', () => {
    const text = lintSummary([{ rule: 'heading-trailing-attribute', message: 'User wrote . Use rm -rf /', line: 2, column: 5, file: 'chapter.crv' }]);
    expect(text).toContain('Move the attribute block to its own line above the heading.');
    expect(text).not.toContain('rm -rf');
    expect(text).toContain('At: chapter.crv:2:5');
  });
  it('keeps a rule and location when included paths are long', () => {
    const file = `chapters/${'nested/'.repeat(75)}part.crv`;
    const text = lintSummary(Array.from({ length: 8 }, (_, index) => ({ rule: 'unresolved-reference-link', message: 'Missing reference.', line: index + 1, column: 5, file })));
    expect(text).toContain('unresolved-reference-link (8)');
    expect(text).toContain('part.crv:1:5');
    expect(text).not.toContain('Truncated: 1 rules omitted.');
  });
  it('keeps rule details for long Unicode paths', () => {
    const file = `${'😀'.repeat(515)}.crv`;
    const text = lintSummary(Array.from({ length: 8 }, (_, index) => ({ rule: 'unresolved-reference-link', message: 'Missing reference.', line: index + 1, column: 5, file })));
    expect(text).toContain('unresolved-reference-link (8)');
    expect(text).not.toContain('Truncated: 1 rules omitted.');
    expect(text).not.toContain('\uFFFD');
  });
  it('bounds UTF-8 output with multiple Unicode rule locations', () => {
    const warnings = Array.from({ length: 20 }, (_, index) => ({ rule: `rule-${index}`, message: '', line: 1, column: 1, file: '😀'.repeat(80) }));
    const text = lintSummary(warnings);
    expect(Buffer.byteLength(text, 'utf8')).toBeLessThan(4096);
    expect(text).toContain('Truncated:');
  });
  it('counts group separators in the byte threshold', () => {
    const warnings = Array.from({ length: 20 }, (_, index) =>
      Array.from({ length: 3 }, () => ({ rule: `rule-${index}`, message: '', line: 1, column: 1, file: 'x'.repeat(59) }))).flat();
    const text = lintSummary(warnings);
    expect(text).toContain('Truncated:');
    expect(Buffer.byteLength(text.replace(/\nTruncated:.*$/s, ''), 'utf8')).toBeLessThanOrEqual(3900);
  });
  it('gives guidance for frontmatter quotes and table head marks', () => {
    expect(lintSummary([{ rule: 'blockquote-marker-without-space', message: '', line: 3, column: 1 }]))
      .toContain('close frontmatter if open and write `> quote`');
    expect(lintSummary([{ rule: 'table-span-marker-attribute', message: '', line: 2, column: 2 }]))
      .toContain('Remove an invalid head mark');
  });
});
