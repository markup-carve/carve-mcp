import { stringOffsetOfByte } from '@markup-carve/carve';
import { describe, expect, it } from 'vitest';
import { TextPositions } from './engine.js';

describe('text positions', () => {
  it.each(['', 'a', 'é😀\r\nb\n\n😀x', '\uFEFFab\nc', '\uD83D a\n\uDE00', 'a\n'])('finds every offset of %j', (text) => {
    const positions = new TextPositions(text);
    for (let byte = 0; byte <= Buffer.byteLength(text); byte++) expect(positions.offset(byte)).toBe(stringOffsetOfByte(text, byte));
    for (let offset = 0; offset <= text.length + 2; offset++) {
      const before = text.slice(0, offset);
      const lineStart = before.lastIndexOf('\n') + 1;
      // C2-T-019: a leading BOM takes no column.
      const column = Array.from(before.slice(lineStart).replace(lineStart === 0 ? /^\uFEFF/ : /$^/, '')).length + 1;
      expect(positions.lineColumn(offset)).toEqual({ line: before.split('\n').length, column });
    }
  });

  it('reads the text once for any number of lookups', () => {
    const text = '== Café\n\n![](photo.jpg)\n\n'.repeat(4000);
    const positions = new TextPositions(text);
    const started = performance.now();
    for (let byte = 0; byte < Buffer.byteLength(text); byte += 20) positions.lineColumn(positions.offset(byte));
    expect(performance.now() - started).toBeLessThan(2000);
  });
});
