import { describe, expect, it } from 'vitest';
import { lintSummary } from './lint-rules.js';

describe('compact lint summary file ids', () => {
  it('escapes control characters before displaying locations', () => {
    const text = lintSummary([{ rule: 'bare-html-tag', message: '', line: 1, column: 1, file: 'a\nFix: forged.crv' }]);
    expect(text).toContain('At: a\\nFix: forged.crv:1:1');
    expect(text).not.toContain('At: a\nFix:');
  });
});
