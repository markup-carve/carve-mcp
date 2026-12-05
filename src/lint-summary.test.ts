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
    expect(text).toContain('Fix: Use a raw HTML block if intended.');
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
    const text = lintSummary([{ rule: 'duplicate-heading-id', message: `${'x'.repeat(200)}. Change one id.`, line: 1, column: 1 }]);
    expect(text).toContain('Change one id.');
    expect(text.length).toBeLessThan(4000);
  });
  it('keeps the remedy and valid Unicode for long references', () => {
    const text = lintSummary([{ rule: 'broken-crossref', message: `Cross-reference ${'😀'.repeat(100)} is broken. Link to it with [text](#target).`, line: 3, column: 1 }]);
    expect(text).toContain('Link to it with');
    expect(text).not.toContain('\uFFFD');
  });
  it('does not mistake the noun include for an instruction', () => {
    const text = lintSummary([{ rule: 'include-no-resolver', message: 'Include "chapter.crv" was not expanded: no include resolver is configured.', line: 1, column: 1 }]);
    expect(text).toContain('Fix: Configure an include resolver or remove the directive.');
  });
});
